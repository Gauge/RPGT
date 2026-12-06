use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const CHAT: &str = "/v1/chat/completions";
pub const MODEL: &str = "fixture-model";

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
    /// The body exactly as sent.
    pub raw: Vec<u8>,
    pub at: Instant,
}

impl Request {
    pub fn user(&self) -> &str {
        self.body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
    }
}

pub struct Reply {
    status: u16,
    body: String,
    retry_after: Option<u64>,
    delay: Duration,
    before_send: Option<Box<dyn FnOnce() + Send>>,
}

impl Reply {
    pub fn raw(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            retry_after: None,
            delay: Duration::ZERO,
            before_send: None,
        }
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self::raw(status, body.to_string())
    }

    pub fn completion(content: &str, finish: &str, reasoning: Option<Value>) -> Self {
        let mut message = json!({"content": content});
        if let Some(reasoning) = reasoning {
            message["reasoning_content"] = reasoning;
        }
        Self::json(
            200,
            json!({
                "choices": [{"message": message, "finish_reason": finish}],
                "usage": {"completion_tokens": 10, "total_tokens": 20}
            }),
        )
    }

    pub fn chat(content: &str) -> Self {
        Self::completion(content, "stop", None)
    }

    pub fn models() -> Self {
        Self::json(200, json!({"data": [{"id": MODEL}]}))
    }

    pub fn tags() -> Self {
        Self::json(200, json!({"models": [{"name": MODEL}]}))
    }

    pub fn retry_after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds);
        self
    }

    pub fn delay(mut self, duration: Duration) -> Self {
        self.delay = duration;
        self
    }

    #[allow(dead_code)]
    pub fn wait(mut self, before_send: impl FnOnce() + Send + 'static) -> Self {
        self.before_send = Some(Box::new(before_send));
        self
    }

    fn write(self, mut stream: TcpStream) -> std::io::Result<()> {
        if let Some(before_send) = self.before_send {
            before_send();
        }
        thread::sleep(self.delay);
        write!(
            stream,
            "HTTP/1.1 {} Scripted\r\nContent-Type: application/json\r\n\
            Content-Length: {}\r\nConnection: close\r\n",
            self.status,
            self.body.len()
        )?;
        if let Some(seconds) = self.retry_after {
            write!(stream, "Retry-After: {seconds}\r\n")?;
        }
        write!(stream, "\r\n{}", self.body)
    }
}

pub type Step = Box<dyn FnOnce(&Request) -> Reply + Send>;

pub type Responder = Box<dyn FnMut(&Request) -> Reply + Send>;

#[derive(Default)]
pub struct Script(
    HashMap<(&'static str, &'static str), VecDeque<Step>>,
    Option<Responder>,
);

impl Script {
    pub fn expect(
        &mut self,
        method: &'static str,
        path: &'static str,
        step: impl FnOnce(&Request) -> Reply + Send + 'static,
    ) {
        self.0
            .entry((method, path))
            .or_default()
            .push_back(Box::new(step));
    }

    pub fn chat(&mut self, reply: Reply) {
        self.expect("POST", CHAT, |_| reply);
    }

    /// Answer chat requests left over once the scripted steps run out, for a
    /// fake model whose request count depends on the recovery ladder.
    #[allow(dead_code)]
    pub fn respond(&mut self, responder: impl FnMut(&Request) -> Reply + Send + 'static) {
        self.1 = Some(Box::new(responder));
    }

    pub fn start(self) -> Server {
        Server::start(self)
    }
}

pub struct Server {
    addr: SocketAddr,
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<Request>>>,
    // The server hands back its remaining script on shutdown for exact assertions.
    remaining: std::sync::mpsc::Receiver<Vec<(&'static str, &'static str, usize)>>,
}

impl Server {
    fn start(mut script: Script) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let (stop, stopped) = std::sync::mpsc::channel();
        let (remaining, result) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            thread::scope(|scope| {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // Accepted sockets inherit the listener's nonblocking mode on Windows.
                            stream.set_nonblocking(false).unwrap();
                            let request = read_request(&stream);
                            let queue = script.0.iter_mut().find(|((method, path), _)| {
                                *method == request.method && *path == request.path
                            });
                            let reply = match (queue, script.1.as_mut()) {
                                (Some((_, steps)), Some(responder)) if steps.is_empty() => {
                                    responder(&request)
                                }
                                (None, Some(responder)) if request.method == "POST" => {
                                    responder(&request)
                                }
                                (queue, _) => match queue {
                                    Some((_, steps)) => steps
                                        .pop_front()
                                        .expect("unexpected extra scripted request")(
                                        &request
                                    ),
                                    None if request.method == "GET"
                                        && request.path == "/v1/models" =>
                                    {
                                        Reply::models()
                                    }
                                    None if request.method == "GET"
                                        && request.path == "/api/tags" =>
                                    {
                                        Reply::tags()
                                    }
                                    None if request.method == "GET" => {
                                        Reply::raw(404, "route unavailable")
                                    }
                                    None => panic!("unscripted request: {request:?}"),
                                },
                            };
                            seen.lock().unwrap().push(request);
                            scope.spawn(move || {
                                // A delayed reply can outlive the client's wait.
                                if let Err(e) = reply.write(stream) {
                                    assert!(
                                        matches!(
                                            e.kind(),
                                            std::io::ErrorKind::BrokenPipe
                                                | std::io::ErrorKind::ConnectionReset
                                                | std::io::ErrorKind::ConnectionAborted
                                        ),
                                        "write failed: {e}"
                                    );
                                }
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if stopped.recv_timeout(Duration::from_millis(2)).is_ok() {
                                break;
                            }
                        }
                        Err(e) => panic!("accept failed: {e}"),
                    }
                }
                let left = script
                    .0
                    .into_iter()
                    .filter_map(|((method, path), steps)| {
                        (!steps.is_empty()).then_some((method, path, steps.len()))
                    })
                    .collect();
                remaining.send(left).unwrap();
            })
        });
        Self {
            addr,
            stop,
            thread: Some(thread),
            requests,
            remaining: result,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn finish(mut self) -> Vec<Request> {
        self.shutdown();
        let remaining = self.remaining.recv().unwrap();
        assert!(
            remaining.is_empty(),
            "unused scripted replies: {remaining:?}"
        );
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn shutdown(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.stop.send(());
            let joined = thread.join();
            if !std::thread::panicking() {
                joined.unwrap();
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn read_request(stream: &TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut start = line.split_whitespace();
    let method = start.next().unwrap().to_owned();
    let path = start.next().unwrap().to_owned();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        assert_ne!(
            reader.read_line(&mut line).unwrap(),
            0,
            "incomplete request headers"
        );
        if line.trim().is_empty() {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_string());
    }
    let length = headers
        .get("content-length")
        .map(|value| value.parse().unwrap())
        .unwrap_or(0);
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    Request {
        method,
        path,
        headers,
        body,
        raw: bytes,
        at: Instant::now(),
    }
}

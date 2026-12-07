use super::*;
use crate::runtime::tests::TestHome;
use rustix::net::{bind, listen, socket, sockopt::set_socket_reuseaddr, AddressFamily, SocketType};
use std::io::{BufRead, BufReader};
use std::net::{SocketAddrV4, TcpStream};
use std::os::unix::fs::PermissionsExt;

fn config() -> ServerConfig {
    ServerConfig {
        startup_timeout: Duration::from_secs(15),
        ..ServerConfig::default()
    }
}

fn cpu() -> Device {
    crate::runtime::Hardware::default().select(true)
}

fn fake(home: &TestHome, device: &Device, config: &ServerConfig) -> PathBuf {
    let backend = device.backend;
    // The script uses exec so the HTTP listener keeps the PID owned by the
    // supervisor. Positional arguments check exactly what the manager sent.
    let executable = home.path().join("fake-llama");
    let context = config.context * u32::from(config.parallel);
    let slots = config.parallel;
    let (layers, device_check, argument_count) = match backend {
        Backend::Cuda | Backend::Vulkan => {
            let (key, logical) = if backend == Backend::Cuda {
                ("CUDA_VISIBLE_DEVICES", "CUDA0")
            } else {
                ("GGML_VK_VISIBLE_DEVICES", "Vulkan0")
            };
            let selector = device.selector.as_deref().unwrap();
            (
                "all",
                format!(
                    "[ \"${{16}} ${{17}}\" = '--device {logical}' ]
[ \"${key}\" = '{selector}' ]"
                ),
                17,
            )
        }
        Backend::Cpu => ("0", String::new(), 15),
    };
    let continuous = if slots > 1 {
        format!("[ \"${{{}}}\" = '--cont-batching' ]", argument_count + 1)
    } else {
        String::new()
    };
    let shift_flag_count = usize::from(config.no_context_shift);
    let argument_count = argument_count + usize::from(slots > 1) + shift_flag_count;
    let context_shift = if config.no_context_shift {
        "for last do :; done\n[ \"$last\" = '--no-context-shift' ]"
    } else {
        ""
    };
    let allow_restart = if slots > 1 && backend == Backend::Cpu {
        format!(
            "if [ \"${{12}}\" = 1 ]; then\n[ \"$8\" = {} ]\n[ \"$#\" = {} ]\nelse\n",
            config.context,
            15 + shift_flag_count
        )
    } else {
        String::new()
    };
    let end_restart = if allow_restart.is_empty() { "" } else { "fi" };
    let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             {allow_restart}\n\
             [ \"$1 $2 $3 $5 $7 $8 $9 ${{10}} ${{11}} ${{12}} ${{13}}\" = '--host 127.0.0.1 --port --model --ctx-size {context} --n-gpu-layers {layers} --parallel {slots} --no-ui' ]\n\
             [ \"${{14}} ${{15}}\" = '--cache-ram 256' ]\n\
             {continuous}\n\
             {device_check}\n\
             [ \"$#\" = {argument_count} ]\n\
             {end_restart}\n\
             {context_shift}\n\
             [ -f \"$6\" ]\n\
             export RPGMRT_HOME='{}' RPGMRT_FAKE_PORT=\"$4\"\n\
             exec '{}' --ignored --exact --test-threads=1 runtime::server::tests::fake_llama_server --nocapture\n",
            home.path().display(),
            std::env::current_exe().unwrap().display(),
        );
    fs::write(&executable, script).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

fn start_fake(home: &TestHome, config: ServerConfig) -> Result<Server> {
    start_fake_on(home, config, cpu())
}

fn start_fake_on(home: &TestHome, config: ServerConfig, device: Device) -> Result<Server> {
    let program = fake(home, &device, &config);
    let model = home.path().join("test.gguf");
    fs::write(&model, b"synthetic model").unwrap();
    Server::start_from_paths(
        SessionFiles::open(home.path())?,
        program,
        model,
        device,
        config,
    )
}

fn journal(home: &TestHome) -> PathBuf {
    home.path().join("runtime/llama-server.pid.json")
}

#[test]
fn managed_qwen_passes_the_profile_context_shift_setting_to_llama_server() {
    let home = TestHome::new();
    let entry = crate::runtime::catalogue_model("qwen3-8-27b").unwrap();
    let config = ServerConfig {
        no_context_shift: true,
        ..config()
    };
    let program = fake(&home, &cpu(), &config);
    let managed = super::super::ManagedModel::start_fixture(
        home.path(),
        entry,
        &program,
        &AtomicBool::new(false),
    )
    .expect("managed Qwen starts with --no-context-shift");
    assert!(managed.endpoint(Duration::ZERO).is_ok());
    let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
    assert!(log.contains("--cache-ram 256 --no-context-shift"));
}

#[test]
fn reports_the_ram_limit_only_when_vram_could_fit_more_slots() {
    let sizing = SlotSizing {
        ram_bytes: Some(16 << 30),
        kv_bytes: 192 << 20,
        one_slot_vram_bytes: None,
        host_ram_bytes_per_slot: None,
        widths: vec![1, 2, 4],
        cuda_uuid: None,
        vram_cap: None,
        vram_reserve: crate::harness::SHARED_VRAM_RESERVE,
        test_memory: None,
    };
    let mut hardware = SlotHardware {
        self_host: true,
        on_gpu: true,
        available_vram_bytes: Some(3 << 30),
        total_ram_bytes: sizing.ram_bytes,
        available_ram_bytes: Some(4608 << 20),
        latency_rising: false,
        vram_reserve_bytes: sizing.vram_reserve,
    };
    let (slots, note) = sizing.fit(&hardware);
    assert_eq!(slots, 2);
    let note = note.unwrap();
    assert_eq!(
        note,
        "Using 2 of 4 parallel requests: low free memory (4.8 GB free)."
    );
    activity::with_test_session(|log| {
        activity::slot_memory_limit(&note);
        assert!(log.poll(Default::default(), 1).events[0]
            .to_string()
            .ends_with(&note));
    });
    hardware.available_vram_bytes = Some((2 << 30) + sizing.kv_bytes);
    assert_eq!(sizing.fit(&hardware), (2, None));
    hardware.available_ram_bytes = None;
    assert_eq!(
        sizing.fit(&hardware),
        (
            1,
            Some("Using 1 of 2 parallel requests: free memory could not be measured.".into())
        )
    );
}

#[test]
fn gives_each_parallel_slot_the_full_profile_context() {
    let home = TestHome::new();
    let server = start_fake(
        &home,
        ServerConfig {
            parallel: 4,
            ..config()
        },
    )
    .unwrap();
    assert_eq!(server.capacity.widths(), [1, 2, 3, 4]);
    let port = server.endpoint(Duration::ZERO).unwrap();
    server.capacity.release_extra_slots().unwrap();
    assert_eq!(server.capacity.widths(), [1]);
    assert_eq!(server.endpoint(Duration::ZERO).unwrap(), port);
    server.stop().unwrap();
    assert!(!journal(&home).exists());
}

fn read_pid(home: &TestHome) -> Option<u32> {
    let bytes = fs::read(journal(home)).ok()?;
    let row: ProcessRecord = serde_json::from_slice(&bytes).unwrap();
    Some(row.pid)
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let started = Instant::now();
    while !predicate() {
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "supervisor state did not change"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn port(endpoint: &str) -> u16 {
    endpoint
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn gpu_visibility_and_logical_device_reach_the_server_command() {
    let mut hardware = crate::runtime::Hardware::preview("desktop");
    for backend in [Backend::Cuda, Backend::Vulkan] {
        let home = TestHome::new();
        if backend == Backend::Vulkan {
            hardware.gpus[0].cuda_uuid = None;
            hardware.gpus[0].vulkan_index = Some(3);
        }
        let device = hardware.select(false);
        assert_eq!(device.backend, backend);
        let server = start_fake_on(&home, config(), device).unwrap();
        assert!(server.endpoint(Duration::ZERO).is_ok());
    }
}

#[test]
fn serves_only_after_health_and_stops_on_drop() {
    let home = TestHome::new();
    let server = start_fake(&home, config()).unwrap();
    let endpoint = server.endpoint(Duration::ZERO).unwrap();
    let pid = read_pid(&home).unwrap();
    assert!(platform::owns_listener(pid, port(&endpoint)).unwrap());
    assert!(start_fake(&home, config())
        .err()
        .unwrap()
        .to_string()
        .contains("managed resource"));
    let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
    assert!(log.contains("health warming up"));
    assert!(log.contains("health ready"));

    drop(server);
    assert!(!journal(&home).exists());
    assert!(platform::process_identity(pid).unwrap().is_none());
    assert!(TcpStream::connect((LISTEN_HOST, port(&endpoint))).is_err());
}

#[test]
fn activity_records_successful_server_lifecycle() {
    let home = TestHome::new();
    activity::with_test_session(|activity| {
        let cursor = activity.poll(Default::default(), usize::MAX).next;
        let server = start_fake(&home, config()).unwrap();
        let port = port(&server.endpoint(Duration::ZERO).unwrap());
        server.stop().unwrap();
        let kinds: Vec<_> = activity
            .poll(cursor, usize::MAX).events.into_iter().filter(|event| {
                matches!(&event.kind,
                    ActivityKind::App(AppEvent::ServerStarted { port: actual, .. } | AppEvent::ServerStopped { port: actual })
                        if *actual == port)
            }).collect();
        assert_eq!(kinds.len(), 2);
        assert!(
            matches!(&kinds[0].kind, ActivityKind::App(AppEvent::ServerStarted { backend, .. }) if backend == "CPU")
        );
        assert!(matches!(
            &kinds[1].kind,
            ActivityKind::App(AppEvent::ServerStopped { .. })
        ));
    });
}

#[test]
fn restarts_same_endpoint_then_caps_crashes() {
    let home = TestHome::new();
    let server = start_fake(
        &home,
        ServerConfig {
            max_restarts: 1,
            ..config()
        },
    )
    .unwrap();
    let endpoint = server.endpoint(Duration::ZERO).unwrap();
    let pid = read_pid(&home).unwrap();
    fs::write(home.path().join("crash"), "").unwrap();

    wait_until(|| read_pid(&home).is_some_and(|restart| restart != pid));
    assert_eq!(server.endpoint(Duration::from_secs(5)).unwrap(), endpoint);
    let restarted = read_pid(&home).unwrap();
    assert!(platform::process_identity(pid).unwrap().is_none());
    fs::write(home.path().join("crash"), "").unwrap();

    wait_until(|| matches!(*server.status.0.lock().unwrap(), State::Failed(_)));
    let error = server.stop().unwrap_err();
    assert!(
        error.to_string().contains("exhausted 1 restarts"),
        "{error:#}"
    );
    assert!(platform::process_identity(restarted).unwrap().is_none());
    assert!(!journal(&home).exists());
}

#[test]
fn a_session_can_start_again_after_the_server_exhausts_its_restarts() {
    let home = TestHome::new();
    let program = fake(&home, &cpu(), &config());
    let session = super::super::ManagedSession::with_fixture_server(program);
    let hardware = super::super::Hardware::default();
    let ensure = || {
        session.ensure(home.path(), "index-translate-2b", &hardware, true, |_| {
            ControlFlow::Continue(())
        })
    };
    let first = ensure().unwrap();
    fs::write(home.path().join("crash"), "").unwrap();
    wait_until(|| {
        first
            .endpoint(Duration::ZERO)
            .is_err_and(|error| error.to_string().contains("exhausted 0 restarts"))
    });
    let recovered = ensure().unwrap();
    assert!(!Arc::ptr_eq(&first, &recovered));
    assert!(recovered.endpoint(Duration::ZERO).is_ok());
    session.stop().unwrap();
    assert!(!journal(&home).exists());
}

#[test]
fn stopping_cold_start_reaps_the_server_and_ready_sessions_remain_reusable() {
    let home = TestHome::new();
    let hold = home.path().join("hold-startup");
    fs::write(&hold, "").unwrap();
    let program = fake(&home, &cpu(), &config());
    let session = super::super::ManagedSession::with_fixture_server(program);
    let hardware = super::super::Hardware::default();
    let cancel = AtomicBool::new(false);
    let ensure = || {
        session.ensure_cancellable(
            home.path(),
            "index-translate-2b",
            &hardware,
            true,
            &cancel,
            |_| ControlFlow::Continue(()),
        )
    };
    let pid = thread::scope(|scope| {
        let starting = scope.spawn(ensure);
        wait_until(|| read_pid(&home).is_some());
        let pid = read_pid(&home).unwrap();
        cancel.store(true, Relaxed);
        let error = starting.join().unwrap().err().expect("loading must stop");
        assert!(crate::llm::stopped(&error), "{error:#}");
        pid
    });
    assert!(platform::process_identity(pid).unwrap().is_none());
    assert!(!journal(&home).exists());
    assert!(session.active_model_id().is_none());

    fs::remove_file(hold).unwrap();
    cancel.store(false, Relaxed);
    let ready = ensure().unwrap();
    cancel.store(true, Relaxed);
    let reused = ensure().unwrap();
    assert!(Arc::ptr_eq(&ready, &reused));
    session.stop().unwrap();
}

#[test]
fn stops_an_orphan_only_when_its_process_identity_matches() {
    let home = TestHome::new();
    fs::create_dir(home.path().join("runtime")).unwrap();
    let cmd = Command::new("/bin/sleep")
        .arg("30")
        .env("RPGMRT_HOME", home.path())
        .spawn()
        .unwrap();
    let mut unrelated = Running {
        child: cmd,
        _job: None,
    };
    let pid = unrelated.child.id();
    let identity = platform::process_identity(pid).unwrap().unwrap();

    let record = ProcessRecord {
        version: 1,
        pid,
        identity: "stale boot or start time".into(),
    };
    fs::write(journal(&home), serde_json::to_vec(&record).unwrap()).unwrap();
    cleanup_orphan(&journal(&home)).unwrap();
    assert!(unrelated.child.try_wait().unwrap().is_none());
    assert!(!journal(&home).exists());

    let record = ProcessRecord { identity, ..record };
    fs::write(journal(&home), serde_json::to_vec(&record).unwrap()).unwrap();
    let managed = start_fake(&home, config()).unwrap();
    assert!(unrelated.child.try_wait().unwrap().is_some());
    assert_ne!(read_pid(&home), Some(pid));
    managed.stop().unwrap();
}

fn recording_fake(home: &TestHome, record_path: &Path, fail_parallel: bool) -> PathBuf {
    let executable = home.path().join("recording-fake-llama");
    let fail_block = if fail_parallel {
        "if [ \"$parallel\" -gt 1 ]; then\n  exit 1\nfi\n"
    } else {
        ""
    };
    let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             port=''\n\
             parallel=''\n\
             while [ \"$#\" -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --port) port=\"$2\"; shift 2 ;;\n\
                 --parallel) parallel=\"$2\"; shift 2 ;;\n\
                 *) shift ;;\n\
               esac\n\
             done\n\
             printf '%s\\n' \"$parallel\" >> '{}'\n\
             {fail_block}\
             export RPGMRT_HOME='{}' RPGMRT_FAKE_PORT=\"$port\"\n\
             exec '{}' --ignored --exact --test-threads=1 runtime::server::tests::fake_llama_server --nocapture\n",
            record_path.display(),
            home.path().display(),
            std::env::current_exe().unwrap().display(),
        );
    fs::write(&executable, script).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

fn read_recorded_parallels(record_path: &Path) -> Vec<u16> {
    fs::read_to_string(record_path)
        .unwrap()
        .lines()
        .map(|line| line.parse::<u16>().unwrap())
        .collect()
}

fn plamo_cuda_sizing(
    probe: impl Fn() -> (Option<u64>, Option<u64>) + Send + Sync + 'static,
) -> (Device, SlotSizing) {
    let hardware = crate::runtime::Hardware::preview("desktop");
    let device = hardware.select(false);
    assert_eq!(device.backend, Backend::Cuda);
    let entry = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
    let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
    let (parallel, sizing) =
        super::super::catalogue::server_slots(entry, profile, &hardware, &device);
    assert_eq!(parallel, 1);
    let mut sizing = sizing.expect("PLaMo 0.8B on CUDA has slot sizing");
    assert_eq!(sizing.one_slot_vram_bytes, Some(692 << 20));
    sizing.test_memory = Some(TestMemory(Arc::new(probe)));
    (device, sizing)
}

#[test]
fn catalogue_model_with_recorded_one_slot_vram_starts_once_at_parallel_slots() {
    let home = TestHome::new();
    let record = home.path().join("invocations.log");
    let program = recording_fake(&home, &record, false);
    let model = home.path().join("plamo.gguf");
    fs::write(&model, b"synthetic model").unwrap();
    let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));

    let server = Server::start_from_paths_sized(
        SessionFiles::open(home.path()).unwrap(),
        program,
        model,
        device,
        config(),
        Some(sizing),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(server.capacity.max(), 24);
    assert_eq!(read_recorded_parallels(&record), vec![24]);
    server.stop().unwrap();
}

#[test]
fn model_without_recorded_one_slot_vram_keeps_two_step_start() {
    let home = TestHome::new();
    let record = home.path().join("invocations.log");
    let program = recording_fake(&home, &record, false);
    let model = home.path().join("user.gguf");
    fs::write(&model, b"synthetic model").unwrap();
    let (device, mut sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));
    sizing.one_slot_vram_bytes = None;

    let server = Server::start_from_paths_sized(
        SessionFiles::open(home.path()).unwrap(),
        program,
        model,
        device,
        config(),
        Some(sizing),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(server.capacity.max(), 24);
    assert_eq!(read_recorded_parallels(&record), vec![1, 24]);
    server.stop().unwrap();
}

#[test]
fn failed_or_memory_short_direct_start_falls_back_to_one_slot() {
    // Case 1: the direct multi-slot process fails to start (e.g. OOM).
    {
        let home = TestHome::new();
        let record = home.path().join("invocations-fail.log");
        let program = recording_fake(&home, &record, true);
        let model = home.path().join("plamo.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));

        let server = Server::start_from_paths_sized(
            SessionFiles::open(home.path()).unwrap(),
            program,
            model,
            device,
            config(),
            Some(sizing),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(server.capacity.max(), 1);
        assert_eq!(read_recorded_parallels(&record), vec![24, 1]);
        server.stop().unwrap();
    }

    // Case 2: the direct multi-slot start becomes healthy, but post-load
    // free VRAM is below the reserve.
    {
        let home = TestHome::new();
        let record = home.path().join("invocations-short.log");
        let program = recording_fake(&home, &record, false);
        let model = home.path().join("plamo.gguf");
        fs::write(&model, b"synthetic model").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_probe = Arc::clone(&calls);
        let (device, sizing) = plamo_cuda_sizing(move || {
            let n = calls_probe.fetch_add(1, Relaxed);
            if n == 0 {
                // Plenty of free VRAM before starting -> chooses 24 slots.
                (Some(8 << 30), Some(16 << 30))
            } else {
                // Below SHARED_VRAM_RESERVE (2 GiB) after loading.
                (Some(256 << 20), Some(16 << 30))
            }
        });

        let server = Server::start_from_paths_sized(
            SessionFiles::open(home.path()).unwrap(),
            program,
            model,
            device,
            config(),
            Some(sizing),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(server.capacity.max(), 1);
        assert_eq!(read_recorded_parallels(&record), vec![24, 1]);
        server.stop().unwrap();
    }
}

#[test]
#[ignore = "launched as the managed sidecar by the lifecycle tests"]
fn fake_llama_server() {
    let port = std::env::var("RPGMRT_FAKE_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let home = PathBuf::from(std::env::var_os("RPGMRT_HOME").unwrap());
    let socket = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    set_socket_reuseaddr(&socket, true).unwrap();
    bind(&socket, &SocketAddrV4::new(LISTEN_HOST, port)).unwrap();
    listen(&socket, 8).unwrap();
    let socket = TcpListener::from(socket);
    socket.set_nonblocking(true).unwrap();
    let mut first = true;
    loop {
        if fs::remove_file(home.join("crash")).is_ok() {
            std::process::exit(42);
        }
        let (mut stream, _) = match socket.accept() {
            Ok(conn) => conn,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut line = String::new();
        let Ok(read) = BufReader::new(&stream).read_line(&mut line) else {
            continue;
        };
        if read == 0 {
            continue;
        }
        assert!(line.starts_with("GET /health "));
        let (status, body) = if first || home.join("hold-startup").exists() {
            println!("health warming up");
            first = false;
            ("503 Service Unavailable", r#"{"status":"loading model"}"#)
        } else {
            println!("health ready");
            ("200 OK", r#"{"status":"ok"}"#)
        };
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    }
}

#[test]
fn only_plamo_08b_enables_unified_kv_in_the_catalogue() {
    for entry in crate::runtime::catalogue_models().unwrap() {
        let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
        if entry.id == "plamo-3-translate-0-8b" {
            assert!(profile.kv_unified);
            assert_eq!(profile.context_budget_tokens, 1024);
        } else {
            assert!(!profile.kv_unified, "unexpected kv_unified on {}", entry.id);
        }
    }
}

#[test]
fn plamo_long_line_over_1024_tokens_succeeds_with_unified_kv_on_context_enforcing_server() {
    let home = TestHome::new();
    let program = home.path().join("fake-ctx-enforcing-llama-server");
    let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             port=''\n\
             prev=''\n\
             for arg in \"$@\"; do\n\
               if [ \"$prev\" = '--port' ]; then port=\"$arg\"; fi\n\
               prev=\"$arg\"\n\
             done\n\
             export RPGMRT_FAKE_PORT=\"$port\" RPGMRT_FAKE_ARGS=\"$*\"\n\
             exec '{}' --ignored --exact runtime::server::tests::fake_context_enforcing_llama_server --nocapture\n",
            std::env::current_exe().unwrap().display(),
        );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();

    let entry = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
    let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
    let model = home.path().join("plamo.gguf");
    fs::write(&model, b"synthetic model").unwrap();
    let (device, sizing) = plamo_cuda_sizing(|| (Some(8 << 30), Some(16 << 30)));
    let cfg_server = ServerConfig {
        context: profile.context_budget_tokens,
        no_context_shift: profile.no_context_shift,
        kv_unified: profile.kv_unified,
        ..config()
    };
    let server = Server::start_from_paths_sized(
        SessionFiles::open(home.path()).unwrap(),
        program,
        model,
        device,
        cfg_server,
        Some(sizing),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(server.capacity.max(), 24);

    let endpoint = server.endpoint(Duration::from_secs(5)).unwrap();
    let mut app_cfg = crate::config::defaults();
    app_cfg.insert(
        crate::config::TRANSLATOR_KEY.into(),
        crate::config::Translator::Managed("plamo-3-translate-0-8b").setting(),
    );
    let llm = crate::llm::Llm::with_prompt_profile(
        &app_cfg,
        &endpoint,
        &entry.download.file_name,
        profile,
        &mut |_| {},
    )
    .unwrap();

    // Single line whose prompt exceeds the 1,024-token per-slot share (1,200 Japanese chars).
    let long_line = "これは長い日本語の文章です。".repeat(86);
    assert!(long_line.chars().count() > 1024);
    let translated = llm
        .translate_single(&long_line, "Japanese", "English", None)
        .expect("long line > 1024 tokens must translate when unified KV is enabled");
    assert!(
        translated.contains("This is a long translated sentence."),
        "unexpected translation: {translated}"
    );

    let log = fs::read_to_string(home.path().join("runtime/llama-server.log")).unwrap();
    assert!(log.contains("--ctx-size 24576"));
    assert!(log.contains("--kv-unified"));
    server.stop().unwrap();
}

#[test]
#[ignore = "launched as the context-enforcing fake llama-server"]
fn fake_context_enforcing_llama_server() {
    let port = std::env::var("RPGMRT_FAKE_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let args: Vec<String> = std::env::var("RPGMRT_FAKE_ARGS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let mut ctx_size: usize = 4096;
    let mut parallel: usize = 1;
    let mut kv_unified = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--ctx-size" if idx + 1 < args.len() => {
                ctx_size = args[idx + 1].parse().unwrap();
                idx += 2;
            }
            "--parallel" if idx + 1 < args.len() => {
                parallel = args[idx + 1].parse().unwrap();
                idx += 2;
            }
            "--kv-unified" => {
                kv_unified = true;
                idx += 1;
            }
            _ => idx += 1,
        }
    }
    // Mirror llama-server b12627: without --kv-unified each slot is capped at ctx_size / parallel;
    // with --kv-unified a single slot can use up to ctx_size from the shared KV pool.
    let slot_limit = if kv_unified {
        ctx_size
    } else {
        ctx_size / parallel.max(1)
    };

    let socket = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    set_socket_reuseaddr(&socket, true).unwrap();
    bind(&socket, &SocketAddrV4::new(LISTEN_HOST, port)).unwrap();
    listen(&socket, 8).unwrap();
    let socket = TcpListener::from(socket);
    loop {
        let (mut stream, _) = socket.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut req_line = String::new();
        if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
            continue;
        }
        let mut content_len = 0usize;
        loop {
            let mut hdr = String::new();
            if reader.read_line(&mut hdr).unwrap_or(0) == 0 || hdr == "\r\n" || hdr == "\n" {
                break;
            }
            if let Some((k, v)) = hdr.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body_buf = vec![0u8; content_len];
        if content_len > 0 {
            use std::io::Read;
            reader.read_exact(&mut body_buf).unwrap();
        }
        let (status, resp) = if req_line.starts_with("GET /health ") {
            ("200 OK", r#"{"status":"ok"}"#.to_owned())
        } else if req_line.starts_with("POST /tokenize ") {
            let v: serde_json::Value = serde_json::from_slice(&body_buf).unwrap();
            let count = v["content"].as_str().unwrap_or("").chars().count();
            let tokens = vec![1u32; count];
            (
                "200 OK",
                serde_json::json!({ "tokens": tokens }).to_string(),
            )
        } else if req_line.starts_with("POST /v1/chat/completions ") {
            let v: serde_json::Value = serde_json::from_slice(&body_buf).unwrap();
            let prompt_tokens: usize = v["messages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| m["content"].as_str())
                        .map(|s| s.chars().count())
                        .sum()
                })
                .unwrap_or(0);
            if prompt_tokens > slot_limit {
                (
                        "400 Bad Request",
                        serde_json::json!({
                            "error": {
                                "code": 400,
                                "message": format!(
                                    "request ({prompt_tokens} tokens) exceeds the available context size ({slot_limit} tokens)"
                                ),
                                "type": "exceed_context_size_error"
                            }
                        })
                        .to_string(),
                    )
            } else {
                let reply = "This is a long translated sentence. ".repeat(10);
                (
                    "200 OK",
                    serde_json::json!({
                        "choices": [{
                            "message": { "role": "assistant", "content": reply.trim() },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": 70,
                            "total_tokens": prompt_tokens + 70
                        }
                    })
                    .to_string(),
                )
            }
        } else {
            ("404 Not Found", "{}".to_owned())
        };
        write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                resp.len()
            )
            .unwrap();
    }
}

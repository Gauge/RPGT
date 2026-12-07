use super::*;
use crate::platform::tests::TestDir;

#[test]
fn retries_when_windows_removes_the_server_executable() {
    let home = TestDir::new();
    let error = Server::start_fixture(
        &home.0,
        home.0.join("llama-server.exe"),
        home.0.join("fixture.gguf"),
        ServerConfig {
            max_restarts: 1,
            ..Default::default()
        },
        &AtomicBool::new(false),
    )
    .err()
    .expect("a missing server must fail");
    let message = format!("{error:#}");
    assert!(
        message.contains("Antivirus") && message.contains("exhausted 1 restarts"),
        "{message}"
    );
    let log = fs::read_to_string(home.0.join("runtime/llama-server.log")).unwrap();
    assert_eq!(
        log.matches("Windows could not open llama-server.exe")
            .count(),
        2,
        "{log}"
    );
}

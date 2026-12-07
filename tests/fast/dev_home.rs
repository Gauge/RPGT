use rpgt::config;
use std::path::PathBuf;

#[test]
fn cargo_tests_run_away_from_the_real_app_dir() {
    let _env = rpgt_test_support::env::lock();
    let resolve = |path: PathBuf| path.canonicalize().unwrap_or(path);
    let real_home = dirs::home_dir().unwrap().join(".rpg-translator");
    let app_dir = std::path::absolute(config::app_dir()).unwrap();
    assert!(
        !resolve(app_dir.clone()).starts_with(resolve(real_home)),
        "Cargo tests would use the user's application data at {}",
        app_dir.display(),
    );
    let configured =
        std::env::var_os("RPGMRT_HOME").expect("Cargo must configure an isolated app directory");
    assert_eq!(app_dir, std::path::absolute(configured).unwrap());
    if let Some(expected) = std::env::var_os("RPGMRT_EXPECTED_HOME") {
        assert_eq!(app_dir, std::path::absolute(expected).unwrap());
    }
}

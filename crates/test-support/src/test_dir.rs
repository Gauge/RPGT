use std::hash::{BuildHasher, RandomState};
use std::time::SystemTime;
use std::{fs, path::PathBuf};

pub struct TestDir(pub PathBuf);

impl Default for TestDir {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDir {
    pub fn new() -> Self {
        loop {
            // Wine can reuse process IDs after a server restart. A fixture name
            // can outlive its directory as a cache key, so include fresh entropy.
            let nonce = RandomState::new().hash_one(SystemTime::now());
            let dir = std::env::temp_dir().join(format!("rt-{nonce:016x}"));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create test fixture: {error}"),
            }
        }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("could not remove test fixture: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TestDir;
    use std::process::Command;

    #[test]
    fn fixture_name_is_fresh_across_processes() {
        const CHILD: &str = "RPGT_TEST_DIR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let dir = TestDir::new();
            let name = dir.0.file_name().unwrap().to_str().unwrap();
            assert!(name.len() <= 19, "fixture name is too long: {name}");
            println!("fixture name: {name}");
            return;
        }

        let next_name = || {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "test_dir::tests::fixture_name_is_fresh_across_processes",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            String::from_utf8(child.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("fixture name: "))
                .unwrap()
                .to_owned()
        };
        // The first child's directory was removed, but a fixture name can
        // still be present in a persistent cache or a diagnostic path.
        assert_ne!(next_name(), next_name());
    }
}

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn emit_version() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    // In a linked worktree HEAD is local and branch refs belong to the common
    // git directory. Ask Git for the paths so either checkout layout works.
    if git(&["rev-parse", "--git-dir"]).is_some() {
        let branch = git(&["symbolic-ref", "-q", "HEAD"]);
        for name in ["HEAD", "packed-refs"].into_iter().chain(branch.as_deref()) {
            if let Some(path) = git(&["rev-parse", "--git-path", name]) {
                if Path::new(&path).exists() {
                    println!("cargo:rerun-if-changed={path}");
                } else if let Some(dir) = Path::new(&path).parent() {
                    // A packed branch gains a loose ref on its next commit.
                    println!("cargo:rerun-if-changed={}", dir.display());
                }
            }
        }
    }
    let version = env!("CARGO_PKG_VERSION");
    // A source export (git archive) has no repository; the packager passes
    // the commit it exported so the build is still identifiable.
    println!("cargo:rerun-if-env-changed=RPGMRT_BUILD_COMMIT");
    let exported = std::env::var("RPGMRT_BUILD_COMMIT")
        .ok()
        .filter(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(hash) = exported
        .as_ref()
        .filter(|hash| hash.len() == 40)
        .cloned()
        .or_else(|| git(&["rev-parse", "HEAD"]))
    {
        println!("cargo:rustc-env=RPGT_FULL_COMMIT={hash}");
    }
    if let Some(hash) = exported.or_else(|| git(&["rev-parse", "--short", "HEAD"])) {
        println!("cargo:rustc-env=RPGT_VERSION={version}+{hash}");
    } else {
        println!("cargo:rustc-env=RPGT_VERSION={version}");
    }
}

/// The Windows resource script: the icon, and the version resource that
/// Properties → Details and the taskbar jump list read the app's name from.
fn resource_script() -> String {
    println!("cargo:rerun-if-changed=LICENSE");
    let license = std::fs::read_to_string("LICENSE").expect("read LICENSE");
    let copyright = license
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Copyright"))
        .expect("LICENSE names its copyright holder")
        .replace('"', "\"\"");
    let version = env!("CARGO_PKG_VERSION");
    let numeric = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        "0",
    ]
    .join(",");
    // VS_FF_PRERELEASE for a version such as 1.0.0-rc.1.
    let flags = if env!("CARGO_PKG_VERSION_PRE").is_empty() {
        "0x0"
    } else {
        "0x2"
    };
    format!(
        r#"1 ICON "assets/rpgt.ico"

1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEFLAGSMASK 0x3f
FILEFLAGS {flags}
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "RPGT"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "rpgt"
            VALUE "LegalCopyright", "{copyright}"
            VALUE "OriginalFilename", "rpgt.exe"
            VALUE "ProductName", "RPGT"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    )
}

fn main() {
    emit_version();
    println!("cargo:rerun-if-env-changed=RPGMRT_WINDRES");
    println!("cargo:rerun-if-changed=assets/rpgt.ico");
    if std::env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-gnu") {
        if let Some(windres) = std::env::var_os("RPGMRT_WINDRES") {
            let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
            let resource = out.join("rpgt.rc");
            let object = out.join("rpgt-resource.o");
            std::fs::write(&resource, resource_script()).unwrap();
            let status = Command::new(windres)
                .args(["--output-format=coff", "--include-dir=."])
                .arg(&resource)
                .arg(&object)
                .status()
                .expect("run windres to embed the RPGT icon and version");
            assert!(
                status.success(),
                "windres failed to embed the RPGT icon and version"
            );
            println!("cargo:rustc-link-arg-bin=rpgt={}", object.display());
        }
    }
}

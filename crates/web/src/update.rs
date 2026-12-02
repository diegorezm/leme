//! Update check and self-update against GitHub releases. The only network
//! access Leme makes on its own, and only to github.com: one request on startup
//! (when `check_updates` is on) or when asked from the palette. Nothing is
//! downloaded until the user says yes.
//!
//! Requests go through the system `curl` (`curl.exe` in System32 on Windows),
//! so Leme carries no HTTP or TLS stack of its own.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "https://github.com/diegorezm/leme";

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Without the leading `v`, e.g. `1.2.0`.
    pub version: String,
}

impl Release {
    pub fn page_url(&self) -> String {
        format!("{REPO}/releases/tag/v{}", self.version)
    }

    fn package_name(&self) -> Option<String> {
        #[cfg(windows)]
        {
            Some(format!("leme-{}-setup.exe", self.version))
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            Some(format!("leme-{}-linux-x64.tar.gz", self.version))
        }
        #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
        {
            None
        }
    }

    fn asset_url(&self, name: &str) -> String {
        format!("{REPO}/releases/download/v{}/{name}", self.version)
    }
}

/// The latest release, if it is newer than this build. Blocks; call it
/// off the UI thread.
pub fn check() -> io::Result<Option<Release>> {
    // /releases/latest redirects to /releases/tag/v<version>.
    let output = curl()
        .args(["-o", NULL_DEVICE, "-w", "%{redirect_url}"])
        .arg(format!("{REPO}/releases/latest"))
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("couldn't reach GitHub"));
    }
    let location = String::from_utf8_lossy(&output.stdout);
    let latest = version_from_url(&location).ok_or_else(|| io::Error::other("no release found"))?;
    Ok(is_newer(&latest, env!("CARGO_PKG_VERSION")).then_some(Release { version: latest }))
}

/// Downloads the release package (Windows installer or Linux tarball) and
/// verifies it against the release's SHA256SUMS.txt. Blocks; call it off the
/// UI thread.
pub fn download(release: &Release) -> io::Result<PathBuf> {
    let name = release
        .package_name()
        .ok_or_else(|| io::Error::other("automatic updates aren't available on this platform"))?;

    let sums = curl()
        .arg("-L")
        .arg(release.asset_url("SHA256SUMS.txt"))
        .output()?;
    let expected = sums
        .status
        .success()
        .then(|| checksum_for(&String::from_utf8_lossy(&sums.stdout), &name))
        .flatten()
        .ok_or_else(|| io::Error::other("the release has no checksum for its package"))?;

    #[cfg(windows)]
    let (target, staging): (PathBuf, Option<PathBuf>) = (std::env::temp_dir().join(&name), None);
    #[cfg(not(windows))]
    let (target, staging) = {
        let dir = create_temp_dir("leme-update")?;
        (dir.join(&name), Some(dir))
    };

    let cleanup = |target: &Path, staging: &Option<PathBuf>| {
        let _ = fs::remove_file(target);
        if let Some(dir) = staging {
            let _ = fs::remove_dir_all(dir);
        }
    };

    let status = match curl()
        .args(["-L", "-o"])
        .arg(&target)
        .arg(release.asset_url(&name))
        .status()
    {
        Ok(status) => status,
        Err(err) => {
            cleanup(&target, &staging);
            return Err(err);
        }
    };
    if !status.success() {
        cleanup(&target, &staging);
        return Err(io::Error::other("download failed"));
    }
    let hash = match sha256(&target) {
        Ok(hash) => hash,
        Err(err) => {
            cleanup(&target, &staging);
            return Err(err);
        }
    };
    if hash != expected {
        cleanup(&target, &staging);
        return Err(io::Error::other("the download doesn't match its checksum"));
    }
    Ok(target)
}

/// Applies the downloaded release package and schedules a relaunch. Blocks on
/// Linux while extracting and installing; call it off the UI thread, then quit
/// the application once it returns `Ok(())`.
pub fn install(package: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        Command::new(package)
            .args(["/SILENT", "/SP-", "/NOCANCEL", "/CLOSEAPPLICATIONS"])
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let prefix = linux_install_prefix_for_current_exe()
            .ok_or_else(|| io::Error::other("this copy of Leme isn't installed"))?;
        let result = apply_linux_archive(package, &prefix);
        let _ = fs::remove_file(package);
        if let Some(parent) = package.parent() {
            let _ = fs::remove_dir(parent);
        }
        let bin = result?;
        spawn_relauncher(&bin, std::process::id())
    }
    #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
    {
        let _ = package;
        Err(io::Error::other(
            "automatic updates aren't available on this platform",
        ))
    }
}

/// Whether this copy was installed into a user-writable location (Inno Setup
/// on Windows, `install.sh` on Linux x86_64). Only installed copies update in
/// place; others open the GitHub release page instead.
pub fn installed() -> bool {
    #[cfg(windows)]
    {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("unins000.exe")))
            .is_some_and(|uninstaller| uninstaller.exists())
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        linux_install_prefix_for_current_exe().is_some_and(|prefix| is_writable_prefix(&prefix))
    }
    #[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
    {
        false
    }
}

/// Opens a release page in the default browser.
pub fn open_page(release: &Release) {
    #[cfg(windows)]
    let opener = "explorer";
    #[cfg(not(windows))]
    let opener = "xdg-open";
    let _ = Command::new(opener).arg(release.page_url()).spawn();
}

/// The version the user chose to skip, if any.
pub fn skipped() -> Option<String> {
    let text = fs::read_to_string(skip_file()?).ok()?;
    Some(text.trim().to_owned()).filter(|v| !v.is_empty())
}

pub fn skip(release: &Release) -> io::Result<()> {
    let path = skip_file().ok_or_else(|| io::Error::other("no cache folder"))?;
    domain::config::write_atomic(&path, &release.version)
}

fn skip_file() -> Option<PathBuf> {
    Some(domain::config::cache_dir()?.join("skipped-update.txt"))
}

#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

pub fn curl() -> Command {
    #[cfg(windows)]
    let mut command = {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Command::new(Path::new(&system).join("System32").join("curl.exe"))
    };
    #[cfg(not(windows))]
    let mut command = Command::new("curl");
    command.args([
        "-sSf",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "120",
    ]);
    no_window(&mut command);
    command
}

#[cfg(not(windows))]
fn sha256(path: &Path) -> io::Result<String> {
    let output = Command::new("sha256sum").arg(path).output()?;
    if !output.status.success() {
        return Err(io::Error::other("couldn't hash the download"));
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .map(str::to_lowercase)
        .filter(|hash| hash.len() == 64)
        .ok_or_else(|| io::Error::other("couldn't hash the download"))
}

#[cfg(windows)]
fn sha256(path: &Path) -> io::Result<String> {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let mut command = Command::new(Path::new(&system).join("System32").join("certutil.exe"));
    command.arg("-hashfile").arg(path).arg("SHA256");
    no_window(&mut command);
    let output = command.output()?;
    // Line 2 is the hash; older Windows separates its bytes with spaces.
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .nth(1)
        .map(|line| line.replace(' ', "").to_lowercase())
        .filter(|hash| hash.len() == 64)
        .ok_or_else(|| io::Error::other("couldn't hash the download"))
}

#[cfg(not(windows))]
fn no_window(_command: &mut Command) {}

/// Keeps console tools from flashing a window.
#[cfg(windows)]
fn no_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn create_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    // Prefer the user's cache folder over /tmp, since /tmp may be mounted noexec.
    let base = domain::config::cache_dir().unwrap_or_else(std::env::temp_dir);
    fs::create_dir_all(&base)?;
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());

    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{prefix}-{pid}-{nanos}-{seq}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("couldn't create a temporary folder"))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
struct TempDirGuard(PathBuf);

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn linux_install_prefix_for_current_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    linux_install_prefix(&exe)
}

/// Infers `PREFIX` when `exe` is installed by `install.sh` at
/// `<PREFIX>/lib/leme/leme` with `<PREFIX>/bin/leme` pointing to it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn linux_install_prefix(exe: &Path) -> Option<PathBuf> {
    if exe.file_name()?.to_str()? != "leme" {
        return None;
    }
    let leme_dir = exe.parent()?;
    if leme_dir.file_name()?.to_str()? != "leme" {
        return None;
    }
    let lib_dir = leme_dir.parent()?;
    if lib_dir.file_name()?.to_str()? != "lib" {
        return None;
    }
    let prefix = lib_dir.parent()?;
    let bin_link = prefix.join("bin").join("leme");
    if fs::canonicalize(&bin_link).ok()? != fs::canonicalize(exe).ok()? {
        return None;
    }
    Some(prefix.to_path_buf())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn is_writable_prefix(prefix: &Path) -> bool {
    let share = prefix.join("share");
    let share_ok = if share.exists() {
        is_writable(&share)
    } else {
        is_writable(prefix)
    };
    is_writable(&prefix.join("lib").join("leme")) && is_writable(&prefix.join("bin")) && share_ok
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn is_writable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const W_OK: core::ffi::c_int = 2;
    extern "C" {
        fn access(pathname: *const core::ffi::c_char, mode: core::ffi::c_int) -> core::ffi::c_int;
    }

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated path for POSIX `access(2)`.
    unsafe { access(c_path.as_ptr(), W_OK) == 0 }
}

/// Extracts a verified Linux release tarball, validates that its binary can
/// run, and installs it into `prefix` via its bundled `install.sh`. Returns
/// the path to `<prefix>/bin/leme`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn apply_linux_archive(archive: &Path, prefix: &Path) -> io::Result<PathBuf> {
    let extract = TempDirGuard(create_temp_dir("leme-extract")?);

    let tar = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(&extract.0)
        .output()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                io::Error::other("tar is not installed")
            } else {
                err
            }
        })?;
    if !tar.status.success() {
        return Err(io::Error::other(command_error(
            "couldn't extract the update",
            &tar,
        )));
    }

    let release_dir = find_extracted_release(&extract.0)?;
    let new_bin = release_dir.join("leme");
    let install_sh = release_dir.join("install.sh");

    // Verify the new binary can start (e.g. compatible glibc) before replacing the working copy.
    let probe = Command::new(&new_bin).arg("--version").output()?;
    if !probe.status.success() {
        return Err(io::Error::other(command_error(
            "the downloaded binary couldn't run",
            &probe,
        )));
    }

    let install = Command::new("sh")
        .arg(&install_sh)
        .env("PREFIX", prefix)
        .output()?;
    if !install.status.success() {
        return Err(io::Error::other(command_error(
            "installer failed",
            &install,
        )));
    }

    Ok(prefix.join("bin").join("leme"))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn find_extracted_release(dir: &Path) -> io::Result<PathBuf> {
    if is_valid_release_dir(dir) {
        return Ok(dir.to_path_buf());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) && is_valid_release_dir(&entry.path()) {
            return Ok(entry.path());
        }
    }
    Err(io::Error::other(
        "the release archive is missing required files",
    ))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn is_valid_release_dir(dir: &Path) -> bool {
    ["install.sh", "leme", "libpdfium.so"].iter().all(|name| {
        fs::symlink_metadata(dir.join(name)).is_ok_and(|meta| meta.file_type().is_file())
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn command_error(context: &str, output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if detail.is_empty() {
        context.to_owned()
    } else {
        format!("{context}: {detail}")
    }
}

/// Spawns a detached helper that waits for `pid` to exit (so state is saved and
/// `leme.sock` is removed) and then execs `bin`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn spawn_relauncher(bin: &Path, pid: u32) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let script = r#"
pid="$1"
bin="$2"
i=0
while [ "$i" -lt 150 ]; do
    stat=$(cat "/proc/$pid/stat" 2>/dev/null) || break
    case "${stat##*) }" in
        Z*) break ;;
    esac
    sleep 0.1 2>/dev/null || sleep 1
    i=$((i + 1))
done
exec "$bin"
"#;

    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script, "--"])
        .arg(pid.to_string())
        .arg(bin)
        .env_remove("LEME_DETACHED")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: `setsid` is async-signal-safe per POSIX and detaches the
    // relauncher into its own session so it survives this process's exit.
    unsafe {
        cmd.pre_exec(|| {
            extern "C" {
                fn setsid() -> core::ffi::c_int;
            }
            if setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn().map(|_| ())
}

/// `1.2.0` from `https://github.com/o/r/releases/tag/v1.2.0`.
fn version_from_url(url: &str) -> Option<String> {
    let tag = url.trim().rsplit_once("/releases/tag/")?.1;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    parse(version).map(|_| version.to_owned())
}

fn parse(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// The hash for `name` in a `sha256sum`-style listing.
fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim() == name && hash.len() == 64).then(|| hash.to_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            version_from_url("https://github.com/d/leme/releases/tag/v1.10.0\n").as_deref(),
            Some("1.10.0")
        );
        assert_eq!(version_from_url("https://github.com/d/leme/releases"), None);
        assert_eq!(version_from_url("https://x/releases/tag/vnext"), None);
        assert!(is_newer("1.10.0", "1.9.3"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.0", "1.0.0"));
        assert!(!is_newer("garbage", "1.0.0"));
    }

    #[test]
    fn checksums() {
        let hash = "a".repeat(64);
        let sums = format!(
            "{hash}  leme-1.1.0-setup.exe\n{}  leme-1.1.0-linux-x64.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(checksum_for(&sums, "leme-1.1.0-setup.exe"), Some(hash));
        assert_eq!(
            checksum_for(&sums, "leme-1.1.0-linux-x64.tar.gz"),
            Some("b".repeat(64))
        );
        assert_eq!(checksum_for(&sums, "missing.exe"), None);
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    mod linux {
        use super::*;
        use std::os::unix::fs::{symlink, PermissionsExt};

        fn write_exec(path: &Path, content: &str) {
            fs::write(path, content).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn make_fake_prefix() -> (TempDirGuard, PathBuf) {
            let root = TempDirGuard(create_temp_dir("leme-test-prefix").unwrap());
            let prefix = root.0.clone();
            let lib_dir = prefix.join("lib").join("leme");
            let bin_dir = prefix.join("bin");
            fs::create_dir_all(&lib_dir).unwrap();
            fs::create_dir_all(&bin_dir).unwrap();

            write_exec(&lib_dir.join("leme"), "#!/bin/sh\necho 'leme 1.0.0'\n");
            fs::write(lib_dir.join("libpdfium.so"), b"old-pdfium").unwrap();
            symlink(lib_dir.join("leme"), bin_dir.join("leme")).unwrap();
            (root, prefix)
        }

        fn build_release_tarball(dir: &Path, version: &str, bin_script: &str) -> PathBuf {
            let folder_name = format!("leme-{version}-linux-x64");
            let stage = dir.join(&folder_name);
            fs::create_dir_all(&stage).unwrap();

            let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap();
            fs::copy(
                repo_root.join("installer").join("install.sh"),
                stage.join("install.sh"),
            )
            .unwrap();
            fs::set_permissions(stage.join("install.sh"), fs::Permissions::from_mode(0o755))
                .unwrap();
            fs::copy(
                repo_root.join("installer").join("leme.desktop"),
                stage.join("leme.desktop"),
            )
            .unwrap();
            fs::copy(
                repo_root.join("installer").join("leme.1"),
                stage.join("leme.1"),
            )
            .unwrap();
            fs::copy(
                repo_root.join("assets").join("icon.svg"),
                stage.join("icon.svg"),
            )
            .unwrap();

            write_exec(&stage.join("leme"), bin_script);
            fs::write(stage.join("libpdfium.so"), format!("pdfium-{version}")).unwrap();

            let archive = dir.join(format!("{folder_name}.tar.gz"));
            let status = Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(dir)
                .arg(&folder_name)
                .status()
                .unwrap();
            assert!(status.success());
            archive
        }

        #[test]
        fn detects_installed_prefix_and_rejects_uninstalled() {
            let (_guard, prefix) = make_fake_prefix();
            let exe = prefix.join("lib").join("leme").join("leme");
            assert_eq!(linux_install_prefix(&exe), Some(prefix.clone()));
            assert!(is_writable_prefix(&prefix));

            // A build-directory binary (target/release/leme) is not an installed copy.
            let dev_dir = TempDirGuard(create_temp_dir("leme-test-dev").unwrap());
            let dev_exe = dev_dir.0.join("target").join("release").join("leme");
            fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
            write_exec(&dev_exe, "#!/bin/sh\necho dev\n");
            assert_eq!(linux_install_prefix(&dev_exe), None);
        }

        #[test]
        fn applies_release_tarball_into_prefix() {
            let (_prefix_guard, prefix) = make_fake_prefix();
            let work = TempDirGuard(create_temp_dir("leme-test-tar").unwrap());
            let archive = build_release_tarball(
                &work.0,
                "2.4.0",
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'leme 2.4.0'; exit 0; fi\nexit 1\n",
            );

            let bin = apply_linux_archive(&archive, &prefix).unwrap();
            assert_eq!(bin, prefix.join("bin").join("leme"));

            let out = Command::new(&bin).arg("--version").output().unwrap();
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "leme 2.4.0");
            assert_eq!(
                fs::read_to_string(prefix.join("lib/leme/libpdfium.so")).unwrap(),
                "pdfium-2.4.0"
            );
            let desktop =
                fs::read_to_string(prefix.join("share/applications/leme.desktop")).unwrap();
            assert!(desktop.contains(&format!("Exec={} ", bin.display())));
            assert!(!prefix.join("lib/leme/.leme.new").exists());
            assert!(!prefix.join("lib/leme/.libpdfium.so.new").exists());
        }

        #[test]
        fn broken_binary_leaves_existing_install_untouched() {
            let (_prefix_guard, prefix) = make_fake_prefix();
            let work = TempDirGuard(create_temp_dir("leme-test-bad").unwrap());
            let archive = build_release_tarball(&work.0, "9.9.9", "#!/bin/sh\nexit 127\n");

            let err = apply_linux_archive(&archive, &prefix).unwrap_err();
            assert!(
                err.to_string().contains("couldn't run"),
                "unexpected error: {err}"
            );

            // Previous version remains intact.
            let out = Command::new(prefix.join("bin/leme"))
                .arg("--version")
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "leme 1.0.0");
            assert_eq!(
                fs::read_to_string(prefix.join("lib/leme/libpdfium.so")).unwrap(),
                "old-pdfium"
            );
        }
    }
}

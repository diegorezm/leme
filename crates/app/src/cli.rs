//! CLI execution: headless subcommands, stdin buffering, Unix detaching,
//! and clean signal shutdown.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::annotations::{self, Annotations};
use domain::cli::{self, Command, ExportOptions, OpenOptions, OpenTarget, SearchOptions};
use domain::config::{self, Config};
use domain::export;
use domain::store::Store;

use crate::instance::{LaunchRequest, LaunchTarget};

/// Validates CLI targets and materializes stdin (if `-` was passed) before
/// forwarding to a running instance or detaching.
pub fn prepare_launch(opts: &OpenOptions) -> Result<LaunchRequest, String> {
    let mut targets = Vec::with_capacity(opts.targets.len());
    for target in &opts.targets {
        match target {
            OpenTarget::Stdin => {
                let path = read_stdin_to_temp()?;
                targets.push(LaunchTarget::File { path, page: None });
            }
            OpenTarget::File { path, page } => {
                let (resolved, page) = resolve_file_target(path, page.as_deref())?;
                targets.push(LaunchTarget::File {
                    path: resolved,
                    page,
                });
            }
            OpenTarget::Url(url) => targets.push(LaunchTarget::Url(url.clone())),
            OpenTarget::Law(query) => targets.push(LaunchTarget::Law(query.clone())),
        }
    }
    Ok(LaunchRequest {
        session: opts.session.clone(),
        page: opts.page.clone(),
        search: opts.search.clone(),
        targets,
    })
}

fn resolve_file_target(
    path: &Path,
    page: Option<&str>,
) -> Result<(PathBuf, Option<String>), String> {
    // If a literal file named `foo.pdf:42` actually exists, open it as-is.
    if let Some(spec) = page {
        let mut literal = path.as_os_str().to_os_string();
        literal.push(":");
        literal.push(spec);
        let literal_path = PathBuf::from(literal);
        if literal_path.is_file() {
            let abs = std::path::absolute(&literal_path).unwrap_or(literal_path);
            return Ok((abs, None));
        }
    }
    let meta = fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if meta.is_dir() {
        return Err(format!("{}: is a directory", path.display()));
    }
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    Ok((abs, page.map(str::to_owned)))
}

fn read_stdin_to_temp() -> Result<PathBuf, String> {
    let mut bytes = Vec::new();
    io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read stdin: {err}"))?;
    if bytes.is_empty() {
        return Err("stdin is empty".to_owned());
    }
    let dir = config::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("stdin");
    fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    prune_old_stdin(&dir);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let path = dir.join(format!("leme-{}-{stamp}.pdf", std::process::id()));
    fs::write(&path, &bytes).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(path)
}

fn prune_old_stdin(dir: &Path) {
    let max_age = Duration::from_secs(24 * 60 * 60);
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pdf") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if stale {
            let _ = fs::remove_file(path);
        }
    }
}

/// On Unix, re-execs Leme detached in its own session when launched from a
/// terminal (unless `--foreground` was passed), freeing the calling shell.
/// Returns `Ok(true)` if the detached child was spawned and the parent
/// should exit immediately.
#[cfg(unix)]
pub fn maybe_detach(opts: &OpenOptions, req: &LaunchRequest) -> Result<bool, String> {
    use std::ffi::OsString;
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    use std::process::{Command as Process, Stdio};

    if opts.foreground || std::env::var_os("LEME_DETACHED").is_some() {
        return Ok(false);
    }
    // Desktop launchers already run without a controlling terminal.
    if !io::stdin().is_terminal() && !io::stdout().is_terminal() && !io::stderr().is_terminal() {
        return Ok(false);
    }

    let exe = std::env::current_exe().map_err(|err| format!("current_exe failed: {err}"))?;
    let mut cmd = Process::new(exe);
    cmd.env("LEME_DETACHED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.arg("--foreground");
    if opts.new_window {
        cmd.arg("--new-window");
    }
    if let Some(session) = &req.session {
        cmd.args(["--session", session]);
    }
    if let Some(page) = &req.page {
        cmd.args(["--page", page]);
    }
    if let Some(search) = &req.search {
        cmd.args(["--search", search]);
    }
    let mut plain_files = Vec::new();
    for target in &req.targets {
        match target {
            LaunchTarget::Law(query) => {
                cmd.args(["--law", query]);
            }
            LaunchTarget::Url(url) => {
                cmd.arg(url);
            }
            LaunchTarget::File {
                path,
                page: Some(spec),
            } => {
                let mut arg = OsString::from(path);
                arg.push(":");
                arg.push(spec);
                cmd.arg(arg);
            }
            LaunchTarget::File { path, page: None } => {
                plain_files.push(path);
            }
        }
    }
    if !plain_files.is_empty() {
        cmd.arg("--");
        for path in plain_files {
            cmd.arg(path);
        }
    }

    // SAFETY: `setsid` is async-signal-safe per POSIX and runs in the freshly
    // forked child right before `exec`, detaching it from the terminal session
    // so `Ctrl+C` or closing the terminal will not kill Leme.
    unsafe {
        cmd.pre_exec(|| {
            extern "C" {
                fn setsid() -> i32;
            }
            if setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn()
        .map_err(|err| format!("failed to detach leme: {err}"))?;
    Ok(true)
}

#[cfg(not(unix))]
pub fn maybe_detach(_opts: &OpenOptions, _req: &LaunchRequest) -> Result<bool, String> {
    Ok(false)
}

/// Installs clean SIGINT / SIGTERM handling on Unix using a self-pipe so
/// `Ctrl+C` or `kill` exits Slint's event loop cleanly, saving state and
/// removing `leme.sock`, with zero polling.
#[cfg(unix)]
pub fn install_signal_handler() {
    use std::sync::atomic::{AtomicI32, Ordering};

    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);

    extern "C" {
        fn pipe(fds: *mut i32) -> i32;
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }

    extern "C" fn on_signal(_sig: i32) {
        let fd = WRITE_FD.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = b'q';
            // SAFETY: `write` on a valid pipe fd is async-signal-safe per POSIX.
            unsafe {
                let _ = write(fd, (&byte as *const u8).cast(), 1);
            }
        }
    }

    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element array for POSIX `pipe`.
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    WRITE_FD.store(write_fd, Ordering::Release);

    // SAFETY: `on_signal` only touches an atomic and calls async-signal-safe `write`.
    unsafe {
        let _ = signal(SIGINT, on_signal);
        let _ = signal(SIGTERM, on_signal);
    }

    let _ = std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            let mut buf = [0u8; 1];
            loop {
                // SAFETY: `read_fd` is exclusively owned by this thread.
                let n = unsafe { read(read_fd, buf.as_mut_ptr().cast(), 1) };
                if n > 0 {
                    let _ = slint::invoke_from_event_loop(|| {
                        let _ = slint::quit_event_loop();
                    });
                    break;
                }
                if n == 0 {
                    break;
                }
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
            // SAFETY: `read_fd` is owned by this thread and never used again.
            unsafe {
                let _ = close(read_fd);
            }
        });
}

#[cfg(not(unix))]
pub fn install_signal_handler() {}

/// Runs a headless CLI command without initializing the GUI.
pub fn run_subcommand(cmd: Command) -> ExitCode {
    config::migrate_legacy_dirs();
    let result = match cmd {
        Command::Help => write_stdout(&format!("{}\n", cli::usage())),
        Command::Version => write_stdout(&format!("leme {}\n", env!("CARGO_PKG_VERSION"))),
        Command::Completions(shell) => write_stdout(cli::completion_script(shell)),
        Command::Recent => run_recent(),
        Command::Sessions { name } => run_sessions(name.as_deref()),
        Command::Export(opts) => run_export(&opts),
        Command::Search(opts) => return run_search(&opts),
        Command::Outline { path } => run_outline(&path),
        Command::Open(_) => Ok(()),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            let _ = writeln!(io::stderr(), "leme: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn write_stdout(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        // Downstream pipe closed early (e.g. `leme recent | head -n 1`).
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

fn run_recent() -> Result<(), String> {
    let store = Store::load();
    let mut out = io::stdout().lock();
    for item in &store.recent {
        match writeln!(out, "{}", item.path.display()) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

fn run_sessions(name: Option<&str>) -> Result<(), String> {
    let store = Store::load();
    let mut out = io::stdout().lock();
    match name {
        None => {
            for session in &store.sessions {
                match writeln!(out, "{}", session.name) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(err) => return Err(err.to_string()),
                }
            }
            Ok(())
        }
        Some(wanted) => {
            let session = find_session(&store, wanted)
                .ok_or_else(|| format!("session '{wanted}' not found"))?;
            for tab in &session.tabs {
                match writeln!(out, "{}", tab.display()) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(err) => return Err(err.to_string()),
                }
            }
            Ok(())
        }
    }
}

fn find_session<'a>(store: &'a Store, name: &str) -> Option<&'a domain::store::Session> {
    store.sessions.iter().find(|s| s.name == name).or_else(|| {
        store
            .sessions
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    })
}

fn run_export(opts: &ExportOptions) -> Result<(), String> {
    let (abs, _) = resolve_file_target(&opts.path, None)?;
    let (config, _) = Config::load();
    let annotations = Annotations::load(&abs);

    let names: Vec<String> = annotations::COLORS
        .iter()
        .map(|(k, _)| config.color_name(k).to_owned())
        .collect();

    let colors = resolve_export_colors(&opts.colors, &names)?;

    let sections: Vec<(usize, String)> = if opts.by_section {
        pdf::read_outline(&abs)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|item| item.page.map(|p| (p, item.title)))
            .collect()
    } else {
        Vec::new()
    };

    let title = abs
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_owned());
    let file = abs
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| title.clone());
    let exported = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let export_opts = export::Options {
        title: &title,
        file: &file,
        exported,
        colors: &colors,
        names: &names,
        sections: &sections,
        by_section: opts.by_section,
    };
    let rendered = export::export(&annotations, opts.format, &export_opts);

    if let Some(dest) = &opts.output {
        fs::write(dest, rendered).map_err(|err| format!("{}: {err}", dest.display()))?;
        Ok(())
    } else {
        write_stdout(&rendered)
    }
}

fn resolve_export_colors(requested: &[String], names: &[String]) -> Result<Vec<String>, String> {
    if requested.is_empty() {
        return Ok(annotations::COLORS
            .iter()
            .map(|(k, _)| (*k).to_owned())
            .collect());
    }
    let mut out = Vec::new();
    for raw in requested {
        let matched = annotations::COLORS
            .iter()
            .enumerate()
            .find(|(i, (key, _))| {
                key.eq_ignore_ascii_case(raw)
                    || names.get(*i).is_some_and(|n| n.eq_ignore_ascii_case(raw))
            })
            .map(|(_, (key, _))| (*key).to_owned());
        match matched {
            Some(key) => {
                if !out.contains(&key) {
                    out.push(key);
                }
            }
            None => {
                return Err(format!(
                    "unknown highlight color '{raw}' (expected one of: yellow, red, green, blue, pink, or a configured color name)"
                ));
            }
        }
    }
    Ok(out)
}

fn run_search(opts: &SearchOptions) -> ExitCode {
    let paths: Vec<PathBuf> = if !opts.paths.is_empty() {
        let mut resolved = Vec::with_capacity(opts.paths.len());
        for p in &opts.paths {
            match resolve_file_target(p, None) {
                Ok((abs, _)) => resolved.push(abs),
                Err(msg) => {
                    let _ = writeln!(io::stderr(), "leme: {msg}");
                    return ExitCode::from(2);
                }
            }
        }
        resolved
    } else {
        let store = Store::load();
        let session = match &opts.session {
            Some(name) => match find_session(&store, name) {
                Some(s) => s,
                None => {
                    let _ = writeln!(io::stderr(), "leme: session '{name}' not found");
                    return ExitCode::FAILURE;
                }
            },
            None => match store.sessions.get(store.current_session) {
                Some(s) => s,
                None => return ExitCode::FAILURE,
            },
        };
        session
            .tabs
            .iter()
            .filter(|p| p.exists())
            .cloned()
            .collect()
    };

    if paths.is_empty() {
        return ExitCode::FAILURE;
    }

    let mut found = false;
    let mut broken_pipe = false;
    let failed = match pdf::search_documents(&paths, &opts.query, |hit| {
        if broken_pipe {
            return;
        }
        found = true;
        let mut out = io::stdout().lock();
        if let Err(err) = writeln!(
            out,
            "{}:{}:{}",
            hit.path.display(),
            hit.page + 1,
            hit.snippet
        ) {
            if err.kind() == io::ErrorKind::BrokenPipe {
                broken_pipe = true;
            }
        }
    }) {
        Ok(failed) => failed,
        Err(err) => {
            let _ = writeln!(io::stderr(), "leme: {err}");
            return ExitCode::from(2);
        }
    };

    for (path, err) in failed {
        let _ = writeln!(io::stderr(), "leme: {}: {err}", path.display());
    }

    if found {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_outline(path: &Path) -> Result<(), String> {
    let (abs, _) = resolve_file_target(path, None)?;
    let items = pdf::read_outline(&abs)?;
    let mut out = io::stdout().lock();
    for item in items {
        let indent = "  ".repeat(item.depth);
        let res = match item.page {
            Some(page) => writeln!(out, "{indent}{}\tp. {}", item.title, page + 1),
            None => writeln!(out, "{indent}{}", item.title),
        };
        match res {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

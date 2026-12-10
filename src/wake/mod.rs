//! Wake drivers: how a sender pokes an idle recipient after its mail is committed.
//!
//! Terminal drivers are data: argv templates for "read the screen" and "type the nudge".
//! tmux and cmux ship as built-in entries; users add more (herdr, zellij, wezterm, ...) in
//! `$TINCAN_DRIVERS`, else `~/.config/tincan/drivers.json`, without rebuilding. Templates run
//! without a shell, one argv element per placeholder, so message text can't inject commands.
//! `cmd:<shell>` is the one coded escape hatch. None is the default: hooks and `tincan wait`.

mod cmd;

use crate::identity::SafeName;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const STDERR_READ_CAP: usize = 4096;

pub trait Waker {
    /// Recent screen text, used to skip a nudge while a turn is running. None = can't tell.
    fn screen(&self) -> Option<String> {
        None
    }
    /// Deliver the nudge text to the recipient.
    fn nudge(&self, text: &str, env: &[(&str, String)]) -> io::Result<()>;
}

/// Names that aren't drivers and can't be redefined.
const RESERVED: [&str; 3] = ["none", "auto", "cmd"];

#[derive(Debug, Clone)]
pub struct Driver {
    pub name: SafeName,
    /// Env var holding this session's target inside the terminal (`--wake auto` reads it).
    pub detect_env: Option<String>,
    /// argv that prints recent screen text. Placeholders: {target}.
    pub screen: Option<Vec<String>>,
    /// argv list run in order to type the nudge. Placeholders: {target} {text} {role} {unread}.
    pub nudge: Vec<Vec<String>>,
    pub builtin: bool,
}

const BUILTINS: &str = r#"[
  {"name": "tmux", "detect_env": "TMUX_PANE",
   "screen": ["tmux", "capture-pane", "-p", "-t", "{target}"],
   "nudge": [["tmux", "send-keys", "-t", "{target}", "-l", "{text}"],
             ["tmux", "send-keys", "-t", "{target}", "Enter"]]},
  {"name": "cmux", "detect_env": "CMUX_SURFACE_ID",
   "screen": ["cmux", "read-screen", "--surface", "{target}", "--lines", "8"],
   "nudge": [["cmux", "send", "--surface", "{target}", "{text}"],
             ["cmux", "send-key", "--surface", "{target}", "Enter"]]}
]"#;

/// User drivers, then built-ins (a user entry with a built-in's name replaces it).
/// User drivers go first so `--wake auto` prefers them: a terminal nested inside another
/// (herdr in cmux) is the one the user configured. Bad user entries are reported, never fatal.
pub fn load() -> (Vec<Driver>, Vec<String>) {
    let mut errors = vec![];
    let mut user: Vec<Driver> = vec![];
    let builtins: Vec<Value> = serde_json::from_str(BUILTINS).expect("built-in drivers parse");
    let mut out: Vec<Driver> = builtins
        .iter()
        .map(|v| parse(v, true).expect("built-in driver valid"))
        .collect();
    match crate::harness::read_optional_config(Some("TINCAN_DRIVERS"), "drivers.json") {
        Ok(Some((path, text))) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(items)) => {
                for item in &items {
                    match parse(item, false) {
                        Ok(d) => {
                            out.retain(|b| b.name != d.name);
                            user.push(d);
                        }
                        Err(e) => errors.push(format!("{}: {e}", path.display())),
                    }
                }
            }
            Ok(_) => errors.push(format!("{}: expected a JSON array", path.display())),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        },
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    user.extend(out);
    (user, errors)
}

fn parse(v: &Value, builtin: bool) -> Result<Driver, String> {
    let argv = |x: &Value| -> Option<Vec<String>> {
        let a: Vec<String> = x
            .as_array()?
            .iter()
            .map(|s| s.as_str().map(str::to_string))
            .collect::<Option<_>>()?;
        (!a.is_empty()).then_some(a)
    };
    let raw_name = v
        .get("name")
        .and_then(Value::as_str)
        .ok_or("driver needs a \"name\"")?;
    if RESERVED.contains(&raw_name) {
        return Err(format!("driver name {raw_name:?} is reserved or invalid"));
    }
    let name = SafeName::parse(raw_name)
        .map_err(|_| format!("driver name {raw_name:?} is reserved or invalid"))?;
    let nudge: Vec<Vec<String>> = v
        .get("nudge")
        .and_then(Value::as_array)
        .map(|steps| steps.iter().map(argv).collect::<Option<_>>())
        .unwrap_or(None)
        .filter(|s: &Vec<Vec<String>>| !s.is_empty())
        .ok_or(format!(
            "driver {name:?} needs \"nudge\": a list of argv arrays"
        ))?;
    let screen = match v.get("screen") {
        None | Some(Value::Null) => None,
        Some(s) => {
            Some(argv(s).ok_or(format!("driver {name:?}: \"screen\" must be an argv array"))?)
        }
    };
    Ok(Driver {
        detect_env: crate::harness::optional_str(v, "detect_env")
            .map_err(|e| format!("driver {name:?}: {e}"))?,
        screen,
        nudge,
        builtin,
        name,
    })
}

impl Driver {
    pub fn describe(&self) -> Value {
        json!({"name": self.name.as_str(), "builtin": self.builtin, "detect_env": self.detect_env,
               "busy_check": self.screen.is_some()})
    }
}

/// A driver bound to one target (pane, surface, ...).
struct Template {
    driver: Driver,
    target: String,
}

pub(crate) fn fill(argv: &[String], vars: &[(&str, &str)]) -> Vec<String> {
    argv.iter().map(|a| fill_one(a, vars)).collect()
}

fn fill_one(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('}') {
            let key = &after_open[..close];
            if let Some((_, val)) = vars.iter().find(|(k, _)| *k == key) {
                out.push_str(val);
                rest = &after_open[close + 1..];
                continue;
            }
        }
        out.push('{');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

pub(crate) fn detach_process_group(cmd: &mut Command, hide_window: bool) {
    #[cfg(unix)]
    {
        let _ = hide_window;
        std::os::unix::process::CommandExt::process_group(cmd, 0);
    }
    #[cfg(windows)]
    {
        // CREATE_NEW_PROCESS_GROUP (0x200), optionally with CREATE_NO_WINDOW (0x0800_0000).
        let flags = if hide_window {
            0x0000_0200 | 0x0800_0000
        } else {
            0x0000_0200
        };
        std::os::windows::process::CommandExt::creation_flags(cmd, flags);
    }
}

fn exec(argv: &[String]) -> io::Result<String> {
    let (prog, args) = argv.split_first().expect("argv checked non-empty");
    run(Command::new(prog).args(args))
}

impl Waker for Template {
    fn screen(&self) -> Option<String> {
        let argv = self.driver.screen.as_ref()?;
        exec(&fill(argv, &[("target", &self.target)])).ok()
    }

    fn nudge(&self, text: &str, env: &[(&str, String)]) -> io::Result<()> {
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let vars = [
            ("target", self.target.as_str()),
            ("text", text),
            ("role", get("TINCAN_WAKE_ROLE")),
            ("unread", get("TINCAN_WAKE_UNREAD")),
        ];
        for step in &self.driver.nudge {
            exec(&fill(step, &vars))?;
        }
        Ok(())
    }
}

fn kinds(drivers: &[Driver]) -> Vec<String> {
    drivers
        .iter()
        .map(|d| d.name.as_str().to_string())
        .chain(["cmd".to_string()])
        .collect()
}

/// Normalise a `--wake` value into a stored spec. `auto` picks the terminal this call runs in.
pub fn resolve(spec: &str) -> Result<Option<String>, String> {
    let (drivers, _) = load();
    match spec {
        "none" => Ok(None),
        "auto" => Ok(drivers.iter().find_map(|d| {
            let target = std::env::var(d.detect_env.as_ref()?).ok()?;
            (!target.is_empty()).then(|| format!("{}:{target}", d.name))
        })),
        _ => {
            let (kind, arg) = spec.split_once(':').unwrap_or((spec, ""));
            let known = kinds(&drivers);
            if arg.is_empty() || !known.iter().any(|k| k == kind) {
                return Err(format!(
                    "bad --wake {spec:?}: use none, auto, or KIND:ARG with KIND one of {}",
                    known.join(", ")
                ));
            }
            Ok(Some(spec.to_string()))
        }
    }
}

pub fn build(spec: &str) -> Option<Box<dyn Waker>> {
    let (kind, arg) = spec.split_once(':')?;
    if kind == "cmd" {
        return Some(Box::new(cmd::Cmd(arg.into())));
    }
    let (drivers, _) = load();
    let driver = drivers.into_iter().find(|d| d.name == kind)?;
    Some(Box::new(Template {
        driver,
        target: arg.into(),
    }))
}

/// Run a helper with a hard timeout so a hung terminal never stalls `send`.
fn run(cmd: &mut Command) -> io::Result<String> {
    run_with_timeout(cmd, std::time::Duration::from_secs(3))
}

fn run_with_timeout(cmd: &mut Command, timeout: std::time::Duration) -> io::Result<String> {
    detach_process_group(cmd, false);
    let stderr_log = StderrLog::open().ok();
    match stderr_log.as_ref() {
        Some(log) => match log.for_child() {
            Ok(stderr) => {
                cmd.stderr(Stdio::from(stderr));
            }
            Err(_) => {
                cmd.stderr(Stdio::null());
            }
        },
        None => {
            cmd.stderr(Stdio::null());
        }
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            #[cfg(windows)]
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wake helper timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stderr_bytes = stderr_log
        .map(|log| log.read_head().unwrap_or_default())
        .unwrap_or_default();
    let mut bytes = vec![];
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_end(&mut bytes)?;
    }
    if !status.success() {
        let mut msg = format!("wake helper exited {status}");
        if let Some(line) = stderr_first_line(&stderr_bytes) {
            msg.push_str(": ");
            msg.push_str(&line);
        }
        return Err(io::Error::other(msg));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Stderr goes to an unlinked owner-only temp file so backgrounded helpers can keep writing
/// without blocking `send` or taking SIGPIPE when we stop reading a pipe.
struct StderrLog {
    file: File,
    #[cfg(windows)]
    path: std::path::PathBuf,
}

impl StderrLog {
    fn open() -> io::Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("tincan-wake-{}-{nanos}-{seq}", std::process::id(),));
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .append(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            fs::remove_file(&path)?;
            Ok(Self { file })
        }
        #[cfg(windows)]
        {
            let file = OpenOptions::new()
                .read(true)
                .append(true)
                .create_new(true)
                .open(&path)?;
            Ok(Self { file, path })
        }
    }

    fn for_child(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn read_head(self) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; STDERR_READ_CAP];
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let n = self.file.read_at(&mut buf, 0)?;
            buf.truncate(n);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let n = self.file.seek_read(&mut buf, 0)?;
            buf.truncate(n);
        }
        Ok(buf)
    }
}

impl Drop for StderrLog {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = fs::remove_file(&self.path);
    }
}

fn stderr_first_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().find(|l| !l.trim().is_empty())?.trim();
    if line.is_empty() {
        return None;
    }
    const MAX: usize = 200;
    Some(if line.len() <= MAX {
        line.to_string()
    } else {
        format!("{}…", &line[..line.floor_char_boundary(MAX)])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_validates_kind_and_arg() {
        assert_eq!(resolve("none").unwrap(), None);
        assert_eq!(resolve("tmux:%3").unwrap().as_deref(), Some("tmux:%3"));
        assert!(resolve("tmux").is_err());
        assert!(resolve("zellij:1").is_err());
    }

    #[test]
    fn placeholders_fill_whole_argv_elements_without_a_shell() {
        let argv = vec!["x".into(), "{text}".into(), "-t={target}".into()];
        let out = fill(&argv, &[("text", "a; rm -rf ~"), ("target", "p1")]);
        assert_eq!(out, vec!["x", "a; rm -rf ~", "-t=p1"]);
    }

    #[test]
    fn fill_is_single_pass_and_does_not_reexpand_values() {
        let argv = vec!["--dir".into(), "{workspace}".into(), "{prompt}".into()];
        let out = fill(
            &argv,
            &[("workspace", "/tmp/{prompt}/repo"), ("prompt", "SECRET")],
        );
        assert_eq!(out, vec!["--dir", "/tmp/{prompt}/repo", "SECRET"]);

        let unknown = fill(
            &["{{target}}".into(), "{unknown}".into()],
            &[("target", "p1")],
        );
        assert_eq!(unknown, vec!["{p1}", "{unknown}"]);
    }

    #[test]
    fn stderr_log_rapid_opens_do_not_collide() {
        let logs: Vec<StderrLog> = (0..64)
            .map(|_| StderrLog::open().expect("unique StderrLog"))
            .collect();
        for (i, log) in logs.into_iter().enumerate() {
            let mut child = log.for_child().unwrap();
            std::io::Write::write_all(&mut child, format!("err-{i}\n").as_bytes()).unwrap();
            let head = log.read_head().unwrap();
            assert_eq!(
                stderr_first_line(&head).as_deref(),
                Some(format!("err-{i}").as_str())
            );
        }
    }

    #[test]
    fn reserved_and_malformed_drivers_rejected() {
        assert!(parse(&json!({"name": "", "nudge": [["x"]]}), false).is_err());
        assert!(parse(&json!({"name": "cmd", "nudge": [["x"]]}), false).is_err());
        assert!(parse(&json!({"name": "../bad", "nudge": [["x"]]}), false).is_err());
        assert!(parse(&json!({"name": "z", "nudge": []}), false).is_err());
        assert!(
            parse(
                &json!({"name": "z", "nudge": [["x"]], "screen": "oops"}),
                false
            )
            .is_err()
        );
        assert!(
            parse(
                &json!({"name": "z", "nudge": [["x"]], "detect_env": 123}),
                false
            )
            .is_err()
        );
        assert!(parse(&json!({"name": "z", "nudge": [["x", "{text}"]]}), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn helper_stderr_surfaces_in_error() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "echo 'Access denied - only processes started inside cmux can connect' >&2; exit 1",
        ]);
        let error = run_with_timeout(&mut command, std::time::Duration::from_secs(3))
            .expect_err("helper should fail");
        let msg = error.to_string();
        assert!(msg.contains("exit status: 1"), "{msg}");
        assert!(
            msg.contains("Access denied - only processes started inside cmux can connect"),
            "{msg}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn helper_background_stderr_does_not_block_send() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 2 >&2 & exit 0"]);
        let started = Instant::now();
        run_with_timeout(&mut command, Duration::from_secs(3)).expect("helper should exit 0");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "elapsed={:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn helper_background_heavy_stderr_is_not_sigpipe_killed() {
        fn on_path(name: &str) -> bool {
            std::env::var_os("PATH").is_some_and(|paths| {
                std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
            })
        }
        if !on_path("perl") {
            eprintln!("skip: perl not on PATH");
            return;
        }
        if !on_path("bash") {
            eprintln!("skip: bash not on PATH");
            return;
        }
        let marker = std::env::temp_dir().join(format!(
            "tincan-wake-marker-{}-{}",
            std::process::id(),
            crate::store::now()
        ));
        let _ = fs::remove_file(&marker);
        let marker_path = marker.to_string_lossy().into_owned();
        let script = format!(
            r#"perl -MPOSIX -e 'if (fork) {{ exit 0 }} POSIX::setsid() or die $!; exec @ARGV' bash -c 'set -e -o pipefail; head -c 200000 </dev/zero | tr "\0" x >&2; sleep 0.3; echo ok > {marker_path:?}' </dev/null >/dev/null & exit 0"#
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        run_with_timeout(&mut command, Duration::from_secs(3)).expect("helper should exit 0");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if fs::read_to_string(&marker)
                .ok()
                .is_some_and(|s| s.trim() == "ok")
            {
                let _ = fs::remove_file(&marker);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "background writer never finished (no SIGPIPE marker)"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // Windows: StderrLog Drop and seek_read path untested here.

    #[cfg(unix)]
    #[test]
    fn timed_out_helper_is_killed() {
        let pid_file = std::env::temp_dir().join(format!(
            "tincan-wake-test-{}-{}",
            std::process::id(),
            crate::store::now()
        ));
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "echo $$ > \"$1\"; exec sleep 30",
            "sh",
            &pid_file.to_string_lossy(),
        ]);
        let started = std::time::Instant::now();
        let error = run_with_timeout(&mut command, std::time::Duration::from_millis(100))
            .expect_err("helper should time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "helper process {pid} leaked");
        let _ = std::fs::remove_file(pid_file);
    }
}

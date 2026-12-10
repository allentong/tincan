use crate::error::{Code, Result, TincanError};
use crate::harness::{self, Profile};
use crate::store::{env_positive_secs, now};
use rusqlite::{Connection, OptionalExtension, params};
use std::cell::OnceCell;

/// Peers bound to no PID (one-shot harnesses) go stale after this long without a call.
pub const HEARTBEAT_TTL_SECS: f64 = 15.0 * 60.0;
/// Waiting peers refresh `last_seen` at most this often during `wait` / `wait --replies-to` and hooks.
pub const HEARTBEAT_REFRESH_SECS: f64 = 60.0;

pub(crate) fn heartbeat_ttl_secs() -> f64 {
    env_positive_secs("TINCAN_HEARTBEAT_TTL_SECS", HEARTBEAT_TTL_SECS)
}

pub(crate) fn heartbeat_refresh_secs() -> f64 {
    env_positive_secs("TINCAN_HEARTBEAT_REFRESH_SECS", HEARTBEAT_REFRESH_SECS)
}

/// What this invocation can learn about the harness that launched it.
#[derive(Debug, Default)]
pub struct Caller {
    pub owner_pid: Option<i64>,
    pub harness: Option<Profile>,
    pub session_key: Option<String>,
    /// Another harness owns an ancestor process, so this session must not claim its terminal.
    pub nested_harness: bool,
}

/// Detects the caller on first use only: `--as`/TINCAN_ROLE calls never walk the process tree.
#[derive(Default)]
pub struct LazyCaller {
    cell: OnceCell<Caller>,
    session_override: Option<String>,
}

impl LazyCaller {
    /// A hook's stdin `session_id` is authoritative over env vars.
    pub fn with_session(session: Option<String>) -> Self {
        LazyCaller {
            cell: OnceCell::new(),
            session_override: session,
        }
    }

    pub fn get(&self) -> &Caller {
        self.cell.get_or_init(|| {
            let mut c = Caller::detect();
            if self.session_override.is_some() {
                c.session_key.clone_from(&self.session_override);
            }
            c
        })
    }
}

impl Caller {
    pub fn detect() -> Self {
        let (owner_pid, harness, nested_harness) = find_harness(&harness::load());
        // TINCAN_OWNER_PID=0 opts out of detection entirely (a plain shell inside an agent session).
        let plain = std::env::var("TINCAN_OWNER_PID").is_ok_and(|p| p == "0");
        let session_key = std::env::var("TINCAN_SESSION").ok().or_else(|| {
            harness
                .as_ref()
                .filter(|_| !plain)
                .and_then(|h| h.session_env.iter().find_map(|v| std::env::var(v).ok()))
        });
        Caller {
            owner_pid,
            harness,
            session_key,
            nested_harness,
        }
    }
}

/// Nearest harness ancestor. The process walk beats env vars because harnesses nest
/// (Claude launching Codex) and children inherit the parent's session vars.
fn find_harness(profiles: &[Profile]) -> (Option<i64>, Option<Profile>, bool) {
    let marked = || {
        profiles
            .iter()
            .find(|p| p.marker_env.iter().any(|v| std::env::var_os(v).is_some()))
            .cloned()
    };
    // An explicit owner (wrappers, tests) skips the walk; the harness then comes from env markers.
    // `0` means "no owner": treat the caller as a plain shell.
    if let Some(pid) = std::env::var("TINCAN_OWNER_PID")
        .ok()
        .and_then(|p| p.parse().ok())
    {
        return ((pid > 0).then_some(pid), marked(), false);
    }
    let mut pid = parent_pid();
    let mut ancestors = vec![];
    for _ in 0..20 {
        if pid <= 1 {
            break;
        }
        let Some((ppid, comm)) = proc_parent(pid) else {
            break;
        };
        ancestors.push((pid, comm));
        pid = ppid;
    }
    let found = match_harness_ancestry(profiles, &ancestors);
    if found.1.is_some() {
        return found;
    }
    // Sandboxed harnesses (Codex seatbelt) hide the process tree: fall back to env markers.
    (None, marked(), false)
}

/// Pick the nearest harness and report whether another harness owns an outer ancestor.
fn match_harness_ancestry(
    profiles: &[Profile],
    ancestors: &[(i64, String)],
) -> (Option<i64>, Option<Profile>, bool) {
    let mut matches = ancestors.iter().filter_map(|(pid, comm)| {
        profiles
            .iter()
            .find(|p| p.process_names.iter().any(|n| matches_harness(comm, n)))
            .map(|p| (*pid, p.clone()))
    });
    let Some((pid, profile)) = matches.next() else {
        return (None, None, false);
    };
    (Some(pid), Some(profile), matches.next().is_some())
}

/// (parent pid, executable path) straight from the kernel: no `ps` fork per ancestor.
#[cfg(target_os = "macos")]
fn proc_parent(pid: i64) -> Option<(i64, String)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    let path = if len > 0 {
        String::from_utf8_lossy(&buf[..len as usize]).into_owned()
    } else {
        let comm = unsafe { std::ffi::CStr::from_ptr(info.pbi_comm.as_ptr()) };
        comm.to_string_lossy().into_owned()
    };
    Some((info.pbi_ppid as i64, path))
}

#[cfg(target_os = "linux")]
fn proc_parent(pid: i64) -> Option<(i64, String)> {
    // /proc/PID/stat is "pid (comm) state ppid ..."; comm may itself contain spaces or parens.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (head, tail) = stat.rsplit_once(')')?;
    let ppid = tail.split_whitespace().nth(1)?.parse().ok()?;
    let path = std::fs::read_link(format!("/proc/{pid}/exe"))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| head.split_once('(').map(|x| x.1).unwrap_or("").to_string());
    Some((ppid, path))
}

#[cfg(windows)]
fn proc_parent(pid: i64) -> Option<(i64, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = None;
    let mut ok = unsafe { Process32FirstW(snap, &mut e) } != 0;
    while ok {
        if i64::from(e.th32ProcessID) == pid {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]);
            found = Some((
                i64::from(e.th32ParentProcessID),
                image_path(pid).unwrap_or(name),
            ));
            break;
        }
        ok = unsafe { Process32NextW(snap, &mut e) } != 0;
    }
    unsafe { CloseHandle(snap) };
    found
}

/// Full executable path; the snapshot only has the file name.
#[cfg(windows)]
fn image_path(pid: i64) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok =
        unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) }
            != 0;
    unsafe { CloseHandle(h) };
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(unix)]
fn parent_pid() -> i64 {
    i64::from(std::os::unix::process::parent_id())
}

#[cfg(windows)]
fn parent_pid() -> i64 {
    proc_parent(i64::from(std::process::id())).map_or(0, |(ppid, _)| ppid)
}

/// A harness binary is named after the harness (`codex`, `grok-cli`), or is a versioned
/// build inside a directory named after it (`~/.local/share/claude/versions/2.1.282`).
fn matches_harness(path: &str, name: &str) -> bool {
    let path = path.to_lowercase().replace('\\', "/");
    let mut parts = path.rsplit('/');
    let base = parts.next().unwrap_or("");
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if harness_base_matches(base, name) {
        return true;
    }
    base.starts_with(|c: char| c.is_ascii_digit()) && parts.any(|dir| dir == name)
}

fn harness_base_matches(base: &str, name: &str) -> bool {
    if base == name {
        return true;
    }
    if base.len() <= name.len() || !base.starts_with(name) {
        return false;
    }
    match base.as_bytes().get(name.len()).copied() {
        Some(b'-') | Some(b'.') => true,
        Some(b) if b.is_ascii_digit() => true,
        _ => false,
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: i64) -> bool {
    // kill(pid, 0) probes without signalling; EPERM still means the process exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
pub fn pid_alive(pid: i64) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        // Access denied still means the process exists.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0;
    unsafe { CloseHandle(h) };
    ok && code == STILL_ACTIVE as u32
}

#[derive(Debug, Clone)]
pub struct Peer {
    pub role: String,
    pub harness: String,
    pub session_key: Option<String>,
    pub pid: Option<i64>,
    pub last_seen: f64,
    pub status: String,
    /// Wake driver spec (`tmux:%3`, `cmux:<surface>`, `cmd:<shell>`), None = hooks/wait only.
    pub wake: Option<String>,
    pub workspace: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerState {
    Active,
    Stale,
    Gone,
}

impl PeerState {
    pub fn as_str(self) -> &'static str {
        match self {
            PeerState::Active => "active",
            PeerState::Stale => "stale",
            PeerState::Gone => "gone",
        }
    }
}

impl Peer {
    /// Two liveness modes: PID-bound for interactive sessions, heartbeat TTL for one-shot peers.
    pub fn state(&self) -> PeerState {
        if self.status == "gone" {
            return PeerState::Gone;
        }
        match self.pid {
            Some(pid) if !pid_alive(pid) => PeerState::Stale,
            None if now() - self.last_seen > heartbeat_ttl_secs() => PeerState::Stale,
            _ => PeerState::Active,
        }
    }
}

pub const PEER_COLS: &str = "role, harness, session_key, pid, last_seen, status, wake, workspace";

pub struct PeerUpsert<'a> {
    pub role: &'a str,
    pub harness: &'a str,
    pub session_key: Option<&'a str>,
    pub pid: Option<i64>,
    pub now: f64,
    pub wake: Option<&'a str>,
    pub workspace: &'a str,
}

pub fn upsert_peer(conn: &Connection, peer: &PeerUpsert<'_>) -> Result<()> {
    conn.execute(
        "INSERT INTO peers(role, harness, session_key, pid, registered_at, last_seen, status, wake, workspace)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'active', ?6, ?7)
         ON CONFLICT(role) DO UPDATE SET harness = excluded.harness, session_key = excluded.session_key,
           pid = excluded.pid, registered_at = excluded.registered_at, last_seen = excluded.last_seen,
           status = 'active', wake = excluded.wake, workspace = excluded.workspace",
        params![
            peer.role,
            peer.harness,
            peer.session_key,
            peer.pid,
            peer.now,
            peer.wake,
            peer.workspace,
        ],
    )?;
    Ok(())
}

pub fn peer_from_row(r: &rusqlite::Row) -> rusqlite::Result<Peer> {
    Ok(Peer {
        role: r.get(0)?,
        harness: r.get(1)?,
        session_key: r.get(2)?,
        pid: r.get(3)?,
        last_seen: r.get(4)?,
        status: r.get(5)?,
        wake: r.get(6)?,
        workspace: r.get(7)?,
    })
}

pub fn get_peer(conn: &Connection, role: &str) -> Result<Option<Peer>> {
    Ok(conn
        .query_row(
            &format!("SELECT {PEER_COLS} FROM peers WHERE role = ?1"),
            [role],
            peer_from_row,
        )
        .optional()?)
}

/// Resolve who is calling. `--as`/TINCAN_ROLE is the contract; session and PID lookups are conveniences.
pub fn whoami(conn: &Connection, as_role: Option<&str>, caller: &LazyCaller) -> Result<Peer> {
    if let Some(role) = as_role
        .map(str::to_string)
        .or_else(|| std::env::var("TINCAN_ROLE").ok())
    {
        return match get_peer(conn, &role)? {
            Some(p) if p.status != "gone" => Ok(p),
            _ => Err(TincanError::new(
                Code::NotRegistered,
                format!("role {role:?} is not registered"),
            )),
        };
    }
    let caller = caller.get();
    if let Some(sk) = &caller.session_key {
        let found = conn
            .query_row(
                &format!("SELECT {PEER_COLS} FROM peers WHERE session_key = ?1 AND status = 'active' ORDER BY last_seen DESC"),
                [sk],
                peer_from_row,
            )
            .optional()?;
        if let Some(mut peer) = found {
            // A resumed session keeps its session id but gets a new PID: rebind instead of going stale.
            // Only when the old owner is dead, so an explicit --pid binding is never overwritten.
            if let (Some(old), Some(new)) = (peer.pid, caller.owner_pid)
                && old != new
                && !pid_alive(old)
                && pid_alive(new)
            {
                conn.execute(
                    "UPDATE peers SET pid = ?1 WHERE role = ?2",
                    params![new, peer.role],
                )?;
                peer.pid = Some(new);
            }
            return Ok(peer);
        }
    }
    if let Some(pid) = caller.owner_pid {
        let found = conn
            .query_row(
                &format!("SELECT {PEER_COLS} FROM peers WHERE pid = ?1 AND status = 'active' ORDER BY last_seen DESC"),
                [pid],
                peer_from_row,
            )
            .optional()?;
        if let Some(peer) = found {
            return Ok(peer);
        }
    }
    Err(TincanError::new(
        Code::NotRegistered,
        "cannot infer identity: pass --as ROLE or set TINCAN_ROLE",
    ))
}

pub fn touch(conn: &Connection, role: &str) -> Result<()> {
    conn.execute(
        "UPDATE peers SET last_seen = ?1 WHERE role = ?2",
        params![now(), role],
    )?;
    Ok(())
}

pub fn touch_if_stale(conn: &Connection, peer: &Peer) -> Result<()> {
    if now() - peer.last_seen >= heartbeat_refresh_secs() {
        touch(conn, &peer.role)?;
    }
    Ok(())
}

/// Safe identifier for roles, harnesses, and wake drivers: 1-64 of `[A-Za-z0-9._-]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeName(String);

impl SafeName {
    pub fn parse(raw: impl Into<String>) -> std::result::Result<Self, String> {
        let s = raw.into();
        if !s.is_empty()
            && s.len() <= 64
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            Ok(Self(s))
        } else {
            Err(format!("{s:?}: use 1-64 letters, digits, '-', '_' or '.'"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for SafeName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for SafeName {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for SafeName {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// `whoami`, registering the caller first if it's an agent session that hasn't joined yet:
/// as its `--as`/TINCAN_ROLE if given, else as its harness name (`claude`, then `claude-2`, ...).
pub fn me(conn: &Connection, as_role: Option<&str>, caller: &LazyCaller) -> Result<Peer> {
    match whoami(conn, as_role, caller) {
        Err(e) if e.code == Code::NotRegistered => auto_register(conn, as_role, caller)?.ok_or(e),
        r => r,
    }
}

fn auto_register(
    conn: &Connection,
    as_role: Option<&str>,
    caller: &LazyCaller,
) -> Result<Option<Peer>> {
    let explicit = as_role
        .map(str::to_string)
        .or_else(|| std::env::var("TINCAN_ROLE").ok());
    if explicit
        .as_deref()
        .is_some_and(|r| SafeName::parse(r).is_err())
    {
        return Ok(None);
    }
    let c = caller.get();
    // Only an agent session auto-registers, and every harness puts its session id in the
    // session's env. A harness process alone isn't enough: a desktop app's run button or a
    // terminal runs under the app's process too, and must register explicitly.
    if c.session_key.is_none() {
        return Ok(None);
    }
    let harness = c.harness.as_ref().map_or("agent", |h| h.name.as_str());
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let free = |role: &str| -> Result<bool> {
        Ok(get_peer(&tx, role)?.is_none_or(|p| p.state() != PeerState::Active))
    };
    let role = match explicit {
        Some(r) if free(&r)? => r,
        Some(_) => return Ok(None),
        None => {
            let mut found = None;
            for n in 1..=99 {
                let r = if n == 1 {
                    harness.to_string()
                } else {
                    format!("{harness}-{n}")
                };
                if free(&r)? {
                    found = Some(r);
                    break;
                }
            }
            let Some(r) = found else { return Ok(None) };
            r
        }
    };
    // Mail belongs to a session, not a role: taking over a stale role starts empty.
    tx.execute("DELETE FROM deliveries WHERE recipient = ?1", [&role])?;
    let t = now();
    let workspace = crate::store::resolve_workspace()?;
    // Auto-registration is the zero-setup path for interactive harnesses. A PID-bound session in
    // a supported terminal can be woken after its last hook returns. Never bind heartbeat-only
    // callers, whose pane may return to a shell while their registration is still alive, or reuse
    // a target held by another active peer (nested harnesses inherit the outer pane's env).
    let detected_wake = c
        .owner_pid
        .filter(|_| !c.nested_harness)
        .and_then(|_| crate::wake::resolve("auto").ok().flatten());
    let wake = match detected_wake {
        Some(spec) => {
            let target_in_use = {
                let mut stmt =
                    tx.prepare(&format!("SELECT {PEER_COLS} FROM peers WHERE wake = ?1"))?;
                stmt.query_map([&spec], peer_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .iter()
                    .any(|p| p.state() == PeerState::Active)
            };
            (!target_in_use).then_some(spec)
        }
        None => None,
    };
    upsert_peer(
        &tx,
        &PeerUpsert {
            role: &role,
            harness,
            session_key: c.session_key.as_deref(),
            pid: c.owner_pid,
            now: t,
            wake: wake.as_deref(),
            workspace: &workspace.to_string_lossy(),
        },
    )?;
    let peer = get_peer(&tx, &role)?;
    tx.commit()?;
    crate::store::note(format!("Registered this session as '{role}'."));
    Ok(peer)
}

#[cfg(test)]
mod tests {
    use super::{SafeName, match_harness_ancestry, matches_harness};
    use crate::harness;

    #[test]
    fn safe_name_bounds_and_charset() {
        assert!(SafeName::parse("claude").is_ok());
        assert!(SafeName::parse("worker_1.beta-2").is_ok());
        assert!(SafeName::parse("a".repeat(64)).is_ok());

        assert!(SafeName::parse("").is_err());
        assert!(SafeName::parse("a".repeat(65)).is_err());
        assert!(SafeName::parse("bad name").is_err());
        assert!(SafeName::parse("../../escape").is_err());
        assert!(SafeName::parse("*").is_err());
    }

    #[test]
    fn harness_matched_by_name_or_versioned_dir() {
        assert!(matches_harness("/opt/homebrew/bin/codex", "codex"));
        assert!(matches_harness(
            "/Users/a/.local/share/claude/versions/2.1.282",
            "claude"
        ));
        assert!(matches_harness("/opt/homebrew/bin/grok", "grok"));
        assert!(matches_harness("/opt/homebrew/bin/grok-cli", "grok"));
        assert!(matches_harness("/opt/homebrew/bin/opencode", "opencode"));
        assert!(!matches_harness("/Applications/Grok Bot Helper", "grok"));
        assert!(!matches_harness("/Users/a/claude/bin/python3", "claude"));
        assert!(!matches_harness("/bin/zsh", "claude"));
    }

    #[test]
    fn harness_matched_in_windows_paths() {
        assert!(matches_harness(
            r"C:\Users\a\AppData\Roaming\npm\codex.exe",
            "codex"
        ));
        assert!(matches_harness(
            r"C:\Users\a\.local\share\claude\versions\2.1.282.exe",
            "claude"
        ));
        assert!(!matches_harness(
            r"C:\Program Files\nodejs\node.exe",
            "claude"
        ));
        assert!(!matches_harness(r"C:\Users\a\claude\python.exe", "claude"));
    }

    #[test]
    fn nested_harness_does_not_own_the_outer_harness_terminal() {
        let profiles = harness::builtins();
        let ancestry = vec![
            (30, "/opt/homebrew/bin/codex".to_string()),
            (20, "/bin/zsh".to_string()),
            (
                10,
                "/Users/a/.local/share/claude/versions/2.1.284".to_string(),
            ),
        ];
        let (pid, profile, nested) = match_harness_ancestry(&profiles, &ancestry);
        assert_eq!(pid, Some(30));
        assert_eq!(profile.unwrap().name, "codex");
        assert!(nested);

        let outer_only = vec![(10, ancestry[2].1.clone())];
        let (pid, profile, nested) = match_harness_ancestry(&profiles, &outer_only);
        assert_eq!(pid, Some(10));
        assert_eq!(profile.unwrap().name, "claude");
        assert!(!nested);
    }

    #[test]
    fn peers_schema_matches_peer_cols_and_upsert() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::store::SCHEMA).unwrap();

        let mut stmt = conn.prepare("PRAGMA table_info(peers)").unwrap();
        let mut table_cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        table_cols.sort();

        let mut expected_cols: Vec<String> = super::PEER_COLS
            .split(',')
            .map(|c| c.trim().to_string())
            .chain(["registered_at".to_string()])
            .collect();
        expected_cols.sort();
        assert_eq!(
            table_cols, expected_cols,
            "peers table schema drifted from PEER_COLS + registered_at"
        );

        super::upsert_peer(
            &conn,
            &super::PeerUpsert {
                role: "worker",
                harness: "claude",
                session_key: Some("sess-1"),
                pid: Some(1234),
                now: 100.0,
                wake: Some("tmux:%1"),
                workspace: "/repo/a",
            },
        )
        .unwrap();
        let first = super::get_peer(&conn, "worker").unwrap().unwrap();
        assert_eq!(first.harness, "claude");
        assert_eq!(first.session_key.as_deref(), Some("sess-1"));
        assert_eq!(first.pid, Some(1234));
        assert_eq!(first.last_seen, 100.0);
        assert_eq!(first.status, "active");
        assert_eq!(first.wake.as_deref(), Some("tmux:%1"));
        assert_eq!(first.workspace, "/repo/a");

        conn.execute("UPDATE peers SET status = 'gone' WHERE role = 'worker'", [])
            .unwrap();

        super::upsert_peer(
            &conn,
            &super::PeerUpsert {
                role: "worker",
                harness: "codex",
                session_key: None,
                pid: None,
                now: 250.0,
                wake: None,
                workspace: "/repo/b",
            },
        )
        .unwrap();
        let updated = super::get_peer(&conn, "worker").unwrap().unwrap();
        assert_eq!(updated.harness, "codex");
        assert_eq!(updated.session_key, None);
        assert_eq!(updated.pid, None);
        assert_eq!(updated.last_seen, 250.0);
        assert_eq!(updated.status, "active");
        assert_eq!(updated.wake, None);
        assert_eq!(updated.workspace, "/repo/b");
        let reg_at: f64 = conn
            .query_row(
                "SELECT registered_at FROM peers WHERE role = 'worker'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reg_at, 250.0);
    }

    #[test]
    fn peers_table_has_single_upsert_site() {
        let needle = concat!("INSERT INTO ", "peers");
        let mut sites = vec![];
        fn walk(dir: &std::path::Path, needle: &str, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, needle, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let count = text.matches(needle).count();
                    for _ in 0..count {
                        out.push(path.display().to_string());
                    }
                }
            }
        }
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        walk(&src_dir, needle, &mut sites);
        assert_eq!(
            sites.len(),
            1,
            "all peers writes must go through identity::upsert_peer; found {sites:?}"
        );
    }
}

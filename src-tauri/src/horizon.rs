use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::paths;
use crate::store::Profile;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HorizonVersion {
    pub tag: String,
    pub dir: String,
    pub client: String,
    pub resources: String,
    pub ready: bool,
    pub source: String,
    pub revision: Option<String>,
    pub minecraft: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningGame {
    pub pid: u32,
    pub game_dir: String,
    pub player: Option<String>,
    pub client: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchApiInfo {
    pub launch_api: String,
    pub horizon: String,
    pub minecraft: String,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Discovery {
    pub versions: Vec<HorizonVersion>,
}

/// Discover clients installed by You Launcher, plus read-only imports of versions that
/// already exist on disk. The official GUI launcher is never required.
pub fn discover(custom_dir: Option<&str>) -> Discovery {
    let mut versions = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut tags: HashSet<String> = HashSet::new();

    for (root, source) in [
        (paths::clients_dir(), "gera"),
        (paths::legacy_horizon_dir(), "legacy"),
    ] {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let Some(version) = inspect(&dir, source) else {
                    continue;
                };
                if source == "legacy" && tags.contains(&version.tag) {
                    continue;
                }
                tags.insert(version.tag.clone());
                seen.insert(canonical(&dir));
                versions.push(version);
            }
        }
    }

    if let Some(custom) = custom_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let dir = PathBuf::from(custom);
        if dir.is_dir() && !seen.contains(&canonical(&dir)) {
            if let Some(mut version) = inspect(&dir, "custom") {
                version.tag = format!("{} (своя)", version.tag);
                versions.push(version);
            }
        }
    }

    versions.sort_by(|a, b| b.tag.cmp(&a.tag));
    Discovery { versions }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn inspect(dir: &Path, source: &str) -> Option<HorizonVersion> {
    let client = dir.join(crate::sysutil::exe("horizon-client"));
    if !client.is_file() {
        return None;
    }
    let tag = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Horizon".into());
    let (resources, minecraft, ready) = prepared_resources(dir);
    Some(HorizonVersion {
        source: source.into(),
        revision: revision_hint(&tag),
        tag,
        dir: dir.to_string_lossy().into_owned(),
        client: client.to_string_lossy().into_owned(),
        resources: resources.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        ready,
        minecraft,
    })
}

/// Resources live in <version>/.local/horizon-client/<minecraft>/. Horizon
/// itself refuses to start without `horizon-resources.json`, so both manifests
/// are required before You Launcher calls a folder ready.
pub fn prepared_resources(version_dir: &Path) -> (Option<PathBuf>, String, bool) {
    let root = version_dir.join(".local/horizon-client");
    let mut fallback: Option<(PathBuf, String, bool)> = None;
    let Ok(entries) = fs::read_dir(&root) else {
        return (None, "26.3".into(), false);
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "26.3".into());
        let ready = dir.join("asset-index.json").is_file()
            && dir.join("horizon-resources.json").is_file();
        if ready {
            return (Some(dir), name, true);
        }
        fallback.get_or_insert((dir, name, false));
    }
    match fallback {
        Some((dir, name, ready)) => (Some(dir), name, ready),
        None => (None, "26.3".into(), false),
    }
}

fn revision_hint(tag: &str) -> Option<String> {
    let tail = tag.rsplit('-').next()?;
    (tail.len() >= 7 && tail.chars().all(|c| c.is_ascii_hexdigit())).then(|| tail.to_string())
}

pub fn resolve<'a>(profile: &Profile, discovery: &'a Discovery) -> Option<&'a HorizonVersion> {
    if let Some(tag) = &profile.horizon_version {
        if let Some(found) = discovery.versions.iter().find(|v| &v.tag == tag) {
            return Some(found);
        }
    }
    discovery
        .versions
        .iter()
        .find(|v| v.ready)
        .or_else(|| discovery.versions.first())
}

pub fn effective_game_dir(paths: &paths::Paths, profile: &Profile) -> PathBuf {
    let dir = PathBuf::from(&profile.game_dir);
    if dir.is_absolute() {
        dir
    } else {
        paths.data.join(dir)
    }
}

pub fn process_alive(pid: u32) -> bool {
    crate::sysutil::process_alive(pid)
}

/// Horizon processes started by You Launcher or by another launcher/script.
#[cfg(windows)]
pub fn running_games() -> Vec<RunningGame> {
    let mut command = Command::new("powershell");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-CimInstance Win32_Process -Filter \"Name='horizon-client.exe'\" | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress",
    ]);
    let output = crate::sysutil::quiet(&mut command)
        .stdin(Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim().trim_start_matches('\u{feff}');
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let items = match value {
        serde_json::Value::Array(items) => items,
        other => vec![other],
    };
    let mut games = Vec::new();
    for item in items {
        let Some(pid) = item.get("ProcessId").and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(line) = item.get("CommandLine").and_then(|v| v.as_str()) else {
            continue;
        };
        let args = split_windows_args(line);
        let mut game_dir = None;
        let mut player = None;
        let mut iter = args.iter().skip(1);
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--game-dir" | "--gameDir" => game_dir = iter.next().cloned(),
                "--name" => player = iter.next().cloned(),
                _ => {}
            }
        }
        games.push(RunningGame {
            pid: pid as u32,
            game_dir: game_dir.unwrap_or_default(),
            player,
            client: args.first().cloned().unwrap_or_default(),
        });
    }
    games
}

/// Split a Windows command line the way the C runtime does: quotes group an
/// argument and are not part of it.
#[cfg(windows)]
fn split_windows_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ' ' | '\t' if !quoted => {
                if started || !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        args.push(current);
    }
    args
}

/// Horizon processes started by You Launcher or by another launcher/script.
#[cfg(not(windows))]
pub fn running_games() -> Vec<RunningGame> {
    let mut games = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return games;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let args: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let Some(client) = args.first() else {
            continue;
        };
        let is_client = Path::new(client)
            .file_name()
            .map(|n| n == crate::sysutil::exe("horizon-client").as_str())
            .unwrap_or(false);
        if !is_client {
            continue;
        }
        let mut game_dir = None;
        let mut player = None;
        let mut iter = args.iter().skip(1);
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--game-dir" | "--gameDir" => game_dir = iter.next().cloned(),
                "--name" => player = iter.next().cloned(),
                _ => {}
            }
        }
        // A legacy client takes the game folder from its working directory.
        if game_dir.is_none() {
            game_dir = fs::read_link(format!("/proc/{pid}/cwd"))
                .ok()
                .map(|path| path.to_string_lossy().into_owned());
        }
        games.push(RunningGame {
            pid,
            game_dir: game_dir.unwrap_or_default(),
            player,
            client: client.clone(),
        });
    }
    games
}

/// Reads `horizon-client --launch-api` with a hard timeout. This starts no game.
pub fn launch_api(client: &Path) -> Option<LaunchApiInfo> {
    let mut probe = Command::new(client);
    probe.arg("--launch-api");
    crate::sysutil::quiet(&mut probe);
    let output = run_with_timeout(&mut probe, Duration::from_secs(4))?;
    let value: serde_json::Value = serde_json::from_slice(&output).ok()?;
    Some(LaunchApiInfo {
        launch_api: value.get("launch_api")?.as_str()?.to_string(),
        horizon: value
            .get("horizon")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string(),
        minecraft: value
            .get("minecraft")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string(),
        options: value
            .get("options")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// What a Horizon client accepts on its command line.
///
/// `--game-dir` and `--home` arrived with Launch API 0.1.0. Older releases
/// (v0.2.97 and before) take the game folder from the working directory and
/// write logs to `HORIZON_HOME` (else the platform data folder), so passing the
/// newer flags makes them exit with "unknown option --game-dir".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchOptions {
    pub game_dir: bool,
    pub home: bool,
}

impl LaunchOptions {
    pub const LEGACY: Self = Self {
        game_dir: false,
        home: false,
    };

    pub fn from_names(names: &[String]) -> Self {
        Self {
            game_dir: names.iter().any(|name| name == "--game-dir" || name == "--gameDir"),
            home: names.iter().any(|name| name == "--home"),
        }
    }
}

/// Asks the client once per binary what it supports. A legacy client refuses
/// `--launch-api`, which is exactly how we recognise it; the answer is cached
/// because probing starts a process.
pub fn launch_options(client: &Path) -> LaunchOptions {
    static CACHE: OnceLock<Mutex<HashMap<String, LaunchOptions>>> = OnceLock::new();
    let key = client.to_string_lossy().into_owned();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(cache) = cache.lock() {
        if let Some(options) = cache.get(&key) {
            return *options;
        }
    }
    let options = launch_api(client)
        .map(|info| LaunchOptions::from_names(&info.options))
        .unwrap_or(LaunchOptions::LEGACY);
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, options);
    }
    options
}

/// Arguments for `horizon-client`. Every value stays a separate argument, so
/// spaces and Cyrillic in paths pass through untouched on Windows and Linux.
pub fn launch_args(
    resources: &Path,
    game_dir: &Path,
    player: &str,
    server: Option<&str>,
    options: LaunchOptions,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--resources"),
        resources.as_os_str().to_owned(),
    ];
    if options.game_dir {
        args.push("--game-dir".into());
        args.push(game_dir.as_os_str().to_owned());
    }
    if options.home {
        args.push("--home".into());
        args.push(game_dir.as_os_str().to_owned());
    }
    args.push("--name".into());
    args.push(player.into());
    if let Some(server) = server {
        args.push("--server".into());
        args.push(server.into());
    }
    args
}

fn run_with_timeout(command: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().ok().flatten() {
            if !status.success() {
                let _ = child.kill();
            }
            return rx.recv_timeout(Duration::from_secs(1)).ok();
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Last lines of the game's own log (horizon writes logs/latest.log into --home).
pub fn tail_log(game_dir: &Path, lines: usize) -> Option<String> {
    let path = game_dir.join("logs/latest.log");
    let text = fs::read_to_string(&path)
        .or_else(|_| {
            fs::read_to_string(
                paths::horizon_data_dir().join("horizon/logs/latest.log"),
            )
        })
        .ok()?;
    let mut collected: Vec<&str> = text.lines().rev().take(lines).collect();
    collected.reverse();
    Some(collected.join("\n"))
}

/// The last disconnect message the game printed, colour codes stripped.
/// Kick texts span several lines, so the line with `disconnected:` is kept
/// together with everything up to the next timestamped log entry.
pub fn last_disconnect(game_dir: &Path) -> Option<String> {
    let path = game_dir.join("logs/latest.log");
    let text = fs::read_to_string(&path)
        .or_else(|_| fs::read_to_string(paths::horizon_data_dir().join("horizon/logs/latest.log")))
        .ok()?;
    let mut lines = text.lines().peekable();
    let mut found: Option<Vec<&str>> = None;
    while let Some(line) = lines.next() {
        let Some((_, message)) = line.split_once("Horizon: disconnected: ") else {
            continue;
        };
        let mut block = vec![message];
        while let Some(next) = lines.peek() {
            if next.starts_with('[') {
                break;
            }
            block.push(next);
            lines.next();
        }
        found = Some(block);
    }
    let block = found?.join("\n");
    let clean = strip_section_codes(&block);
    let trimmed = clean.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn strip_section_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '§' {
            chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_version(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gera-horizon-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_multiline_disconnect_message() {
        let dir = temp_version("kick");
        let logs = dir.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(
            logs.join("latest.log"),
            "[18:00:00] [Render thread/INFO]: Horizon 0.1.0\n\
             [18:00:01] [Render thread/INFO]: Horizon: disconnected: Первый отказ\n\
             [18:00:02] [Render thread/INFO]: Horizon: disconnected: §cОбнаружен новый IP\n\
             \n\
             §7Запрос отправлен в Telegram.\n\
             [18:00:03] [Render thread/INFO]: Horizon: first frame after 1 ms\n",
        )
        .unwrap();
        let text = last_disconnect(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(text.starts_with("Обнаружен новый IP"));
        assert!(text.contains("Запрос отправлен в Telegram."));
        assert!(!text.contains('§'));
        assert!(!text.contains("first frame"));
    }

    #[test]
    fn half_prepared_folder_is_not_ready() {
        let dir = temp_version("half");
        let resources = dir.join(".local/horizon-client/26.3");
        fs::create_dir_all(&resources).unwrap();
        fs::write(resources.join("asset-index.json"), b"{\"objects\":{}}").unwrap();
        let (_path, _minecraft, ready) = prepared_resources(&dir);
        assert!(!ready, "asset-index.json alone must not count as ready");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fully_prepared_folder_is_ready() {
        let dir = temp_version("full");
        let resources = dir.join(".local/horizon-client/26.3");
        fs::create_dir_all(&resources).unwrap();
        fs::write(resources.join("asset-index.json"), b"{\"objects\":{}}").unwrap();
        fs::write(
            resources.join("horizon-resources.json"),
            b"{\"minecraft\":\"26.3\"}",
        )
        .unwrap();
        let (path, minecraft, ready) = prepared_resources(&dir);
        assert!(ready);
        assert_eq!(minecraft, "26.3");
        assert_eq!(path.unwrap(), resources);
        let _ = fs::remove_dir_all(&dir);
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn launch_options_read_the_advertised_flags() {
        assert_eq!(
            LaunchOptions::from_names(&["--resources".into(), "--game-dir".into(), "--home".into()]),
            LaunchOptions {
                game_dir: true,
                home: true
            }
        );
        // `--gameDir` is the documented alias of `--game-dir`.
        assert_eq!(
            LaunchOptions::from_names(&["--gameDir".into()]),
            LaunchOptions {
                game_dir: true,
                home: false
            }
        );
        assert_eq!(
            LaunchOptions::from_names(&["--resources".into(), "--name".into()]),
            LaunchOptions::LEGACY
        );
    }

    #[test]
    fn legacy_args_leave_the_game_folder_to_the_working_directory() {
        let resources = Path::new("/home/игрок/Мои файлы/resources");
        let game_dir = Path::new("C:\\Users\\Игрок\\AppData\\Roaming\\.minecraft");
        let args = strings(&launch_args(
            resources,
            game_dir,
            "Стив",
            Some("127.0.0.1:25565"),
            LaunchOptions::LEGACY,
        ));
        assert_eq!(
            args,
            vec![
                "--resources",
                "/home/игрок/Мои файлы/resources",
                "--name",
                "Стив",
                "--server",
                "127.0.0.1:25565",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--game-dir" || arg == "--gameDir"));
        assert!(!args.iter().any(|arg| arg == "--home"));
    }

    #[test]
    fn new_args_pass_paths_as_single_arguments() {
        let resources = Path::new("/home/игрок/Мои файлы/resources");
        let game_dir = Path::new("C:\\Users\\Игрок\\AppData\\Roaming\\.minecraft");
        let args = strings(&launch_args(
            resources,
            game_dir,
            "Стив",
            None,
            LaunchOptions {
                game_dir: true,
                home: true,
            },
        ));
        assert_eq!(
            args,
            vec![
                "--resources",
                "/home/игрок/Мои файлы/resources",
                "--game-dir",
                "C:\\Users\\Игрок\\AppData\\Roaming\\.minecraft",
                "--home",
                "C:\\Users\\Игрок\\AppData\\Roaming\\.minecraft",
                "--name",
                "Стив",
            ]
        );
    }

    #[cfg(unix)]
    fn fake_client(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_version(name);
        let client = dir.join("horizon-client");
        fs::write(&client, body).unwrap();
        fs::set_permissions(&client, fs::Permissions::from_mode(0o755)).unwrap();
        client
    }

    #[test]
    #[cfg(unix)]
    fn a_client_without_launch_api_is_treated_as_legacy() {
        let client = fake_client(
            "legacy-probe",
            "#!/bin/sh\necho 'Horizon: unknown option --launch-api' >&2\nexit 1\n",
        );
        assert_eq!(launch_options(&client), LaunchOptions::LEGACY);
        let _ = fs::remove_dir_all(client.parent().unwrap());
    }

    #[test]
    #[cfg(unix)]
    fn a_client_that_advertises_the_flags_gets_them() {
        let client = fake_client(
            "new-probe",
            "#!/bin/sh\nprintf '%s' '{\"launch_api\":\"0.1.0\",\"options\":[{\"name\":\"--game-dir\"},{\"name\":\"--home\"}]}'\n",
        );
        assert_eq!(
            launch_options(&client),
            LaunchOptions {
                game_dir: true,
                home: true
            }
        );
        let _ = fs::remove_dir_all(client.parent().unwrap());
    }
}

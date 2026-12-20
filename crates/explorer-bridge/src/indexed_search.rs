use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::{ResolvedExecutable, resolver::executable_identity};

const MAX_REPLY_BYTES: u64 = 512 * 1024;

pub fn query_indexed_paths(
    explorer: &ResolvedExecutable,
    query: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Vec<PathBuf> {
    query_with_helper(
        resolve_indexed_helper(Some(&explorer.path), None),
        query,
        deadline,
        cancelled,
    )
}

/// A standalone SuperDesktop can ship the read-only query helper alongside
/// itself even when it is paired with an older SuperExplorer installation.
pub fn query_launcher_indexed_paths(
    explorer: Option<&ResolvedExecutable>,
    query: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Vec<PathBuf> {
    let launcher = std::env::current_exe().ok();
    query_with_helper(
        resolve_indexed_helper(explorer.map(|resolved| resolved.path.as_path()), launcher.as_deref()),
        query,
        deadline,
        cancelled,
    )
}

fn resolve_indexed_helper(explorer: Option<&Path>, launcher: Option<&Path>) -> Option<PathBuf> {
    [
        (explorer, format!("superexplorer-indexed-search{}", std::env::consts::EXE_SUFFIX)),
        (launcher, format!("superdesktop-indexed-search{}", std::env::consts::EXE_SUFFIX)),
    ]
    .into_iter()
    .find_map(|(owner, name)| {
        let directory = owner?.parent()?.canonicalize().ok()?;
        let helper = directory.join(name);
        executable_identity(&helper).ok()?;
        let helper = helper.canonicalize().ok()?;
        (helper.parent() == Some(directory.as_path())).then_some(helper)
    })
}

fn query_with_helper(
    helper: Option<PathBuf>,
    query: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Vec<PathBuf> {
    if query.len() > 512
        || deadline <= Instant::now()
        || cancelled.load(Ordering::Relaxed)
    {
        return Vec::new();
    }
    let Some(helper) = helper else {
        #[cfg(not(windows))]
        return locate::query(query, deadline, cancelled);
        #[cfg(windows)]
        return Vec::new();
    };
    let Ok(mut child) = Command::new(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let result = (|| {
        child.stdin.take()?.write_all(query.as_bytes()).ok()?;
        let output = child.stdout.take()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("superdesktop-indexed-search-output".into())
            .spawn(move || {
                let mut buffer = Vec::new();
                let result = output.take(MAX_REPLY_BYTES + 1).read_to_end(&mut buffer);
                let _ = sender.send(result.map(|_| buffer));
            })
            .ok()?;
        let mut reply = None;
        while Instant::now() < deadline && !cancelled.load(Ordering::Relaxed) {
            if reply.is_none() {
                match receiver.try_recv() {
                    Ok(result) => reply = Some(result.ok()?),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => return None,
                }
            }
            if let Some(status) = child.try_wait().ok()? {
                if !status.success() {
                    return None;
                }
                if let Some(reply) = reply {
                    if reply.len() as u64 > MAX_REPLY_BYTES {
                        return None;
                    }
                    return serde_json::from_slice::<Vec<PathBuf>>(&reply)
                        .ok()
                        .filter(|paths| paths.len() <= 32);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    })();

    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    // A helper that cannot answer (SuperExplorer builds without a Linux index
    // helper exit non-zero) falls back to the locate database.
    #[cfg(not(windows))]
    return result.unwrap_or_else(|| locate::query(query, deadline, cancelled));
    #[cfg(windows)]
    result.unwrap_or_default()
}

/// `plocate`/`locate` basename search, used on Linux when no index helper
/// is installed next to SuperExplorer or SuperDesktop.
#[cfg(not(windows))]
mod locate {
    use std::{
        io::{BufRead, BufReader},
        path::PathBuf,
        process::{Command, Stdio},
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };

    const MAX_RESULTS: usize = 32;

    pub(super) fn query(query: &str, deadline: Instant, cancelled: &AtomicBool) -> Vec<PathBuf> {
        let query = query.trim();
        if query.is_empty() || query.contains('\0') {
            return Vec::new();
        }
        let Some(program) = ["plocate", "locate"].into_iter().find(|program| on_path(program)) else {
            return Vec::new();
        };
        let Ok(mut child) = Command::new(program)
            .args(["--ignore-case", "--basename", "--limit", "128", "--"])
            .arg(query)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return Vec::new();
        };
        let Some(stdout) = child.stdout.take() else {
            return Vec::new();
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("superdesktop-locate-output".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(PathBuf::from(line)).is_err() {
                        break;
                    }
                }
            });
        let mut paths = Vec::new();
        while paths.len() < MAX_RESULTS && Instant::now() < deadline && !cancelled.load(Ordering::Relaxed) {
            match receiver.recv_timeout(Duration::from_millis(10)) {
                Ok(path) => {
                    // Hidden trees and stale entries are not useful launcher results.
                    let hidden = path
                        .components()
                        .any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
                    if !hidden && path.exists() {
                        paths.push(path);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        paths
    }

    fn on_path(program: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutableCandidate;

    #[test]
    #[ignore = "requires SUPERDESKTOP_TEST_INDEXED_SEARCH and a ready Windows system volume index"]
    fn real_indexed_helper_reaches_files_outside_launcher_roots() {
        let helper = PathBuf::from(std::env::var_os("SUPERDESKTOP_TEST_INDEXED_SEARCH").unwrap());
        let explorer = ResolvedExecutable {
            path: helper
                .canonicalize()
                .unwrap()
                .with_file_name("SuperExplorer.exe"),
            candidate: ExecutableCandidate::Adjacent,
            identity: String::new(),
        };
        let started = Instant::now();
        let paths = query_indexed_paths(
            &explorer,
            "notepad.exe",
            started + Duration::from_millis(950),
            &AtomicBool::new(false),
        );
        assert!(paths.iter().any(|path| {
            path.is_file()
                && path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("notepad.exe"))
        }));
        println!(
            "{} indexed matches in {} ms",
            paths.len(),
            started.elapsed().as_millis()
        );
    }
}

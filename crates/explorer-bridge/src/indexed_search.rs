use std::{
    io::{Read, Write},
    path::PathBuf,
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
    let helper = explorer
        .path
        .with_file_name("superexplorer-indexed-search.exe");
    if query.len() > 512
        || executable_identity(&helper).is_err()
        || deadline <= Instant::now()
        || cancelled.load(Ordering::Relaxed)
    {
        return Vec::new();
    }
    let Ok(helper) = helper.canonicalize() else {
        return Vec::new();
    };
    if helper.parent() != explorer.path.parent() {
        return Vec::new();
    }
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
    result.unwrap_or_default()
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

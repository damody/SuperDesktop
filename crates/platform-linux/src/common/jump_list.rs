//! Linux counterpart of `platform-win::common::jump_list`.
//!
//! Jump-list tasks come from the `[Desktop Action …]` groups of the
//! application's `.desktop` file; plain executables get a single
//! "Open new window" task like on Windows.

use std::path::{Path, PathBuf};

use shell_provider_protocol::{CommandDescriptor, CommandId, CommandRisk, JumpListResponse};

use super::start_search::desktop_entry;

pub fn enumerate(application_id: &str, limit: usize) -> JumpListResponse {
    let mut tasks = Vec::new();
    if let Some(entry) = desktop_entry::find_entry(application_id) {
        tasks.push(CommandDescriptor {
            id: CommandId(format!("jump:launch:{}", entry.path.display())),
            label: entry.name.clone(),
            enabled: true,
            risk: CommandRisk::Normal,
            children: Vec::new(),
        });
        for action in entry.actions.iter().take(limit.max(1)) {
            tasks.push(CommandDescriptor {
                id: CommandId(format!("jump:launch:{}#{}", entry.path.display(), action.id)),
                label: action.name.clone(),
                enabled: true,
                risk: CommandRisk::Normal,
                children: Vec::new(),
            });
        }
    } else if let Some(path) = PathBuf::from(application_id)
        .canonicalize()
        .ok()
        .filter(|path| path.is_file())
    {
        tasks.push(command_for_path("launch", "Open new window", &path));
    }
    JumpListResponse {
        recent: Vec::new(),
        frequent: Vec::new(),
        tasks,
    }
}

fn command_for_path(prefix: &str, fallback: &str, path: &Path) -> CommandDescriptor {
    let label = path
        .file_stem()
        .or_else(|| path.file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(fallback)
        .to_owned();
    CommandDescriptor {
        id: CommandId(format!("jump:{prefix}:{}", path.display())),
        label,
        enabled: true,
        risk: CommandRisk::Normal,
        children: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_application_has_no_tasks() {
        let response = enumerate("/definitely/missing/application", 8);
        assert!(response.tasks.is_empty());
    }

    #[test]
    fn executable_path_gets_launch_task() {
        let response = enumerate("/bin/sh", 8);
        assert_eq!(response.tasks.len(), 1);
        assert!(response.tasks[0].id.0.starts_with("jump:launch:"));
    }
}

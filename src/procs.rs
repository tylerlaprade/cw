use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Occupant {
    pub pid: u32,
    pub command: String,
}

pub struct CwdTable {
    processes: HashMap<u32, Process>,
    ancestors: Vec<u32>,
}

struct Process {
    parent: u32,
    command: String,
    cwd: Option<PathBuf>,
}

impl CwdTable {
    pub fn read() -> Result<Self> {
        let output = Command::new("lsof")
            .args(["-n", "-P", "-R", "-d", "cwd", "-F", "pRcn"])
            .current_dir("/")
            .output()
            .context("starting lsof")?;
        let processes = parse(&String::from_utf8_lossy(&output.stdout));
        if processes.is_empty() {
            bail!(
                "lsof listed no working folders: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let ancestors = ancestors_of(std::process::id(), &processes);
        Ok(Self {
            processes,
            ancestors,
        })
    }

    pub fn occupants(&self, folder: &Path) -> Vec<Occupant> {
        let folder = folder
            .canonicalize()
            .unwrap_or_else(|_| folder.to_path_buf());
        let mut inside: Vec<Occupant> = self
            .processes
            .iter()
            .filter(|(pid, _)| !self.ancestors.contains(pid))
            .filter(|(_, process)| {
                process
                    .cwd
                    .as_ref()
                    .is_some_and(|cwd| cwd.starts_with(&folder))
            })
            .map(|(pid, process)| Occupant {
                pid: *pid,
                command: process.command.clone(),
            })
            .collect();
        inside.sort_by_key(|occupant| occupant.pid);
        inside
    }
}

fn ancestors_of(pid: u32, processes: &HashMap<u32, Process>) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut current = pid;
    while let Some(process) = processes.get(&current) {
        if process.parent <= 1 || chain.contains(&process.parent) {
            break;
        }
        current = process.parent;
        chain.push(current);
    }
    chain
}

fn parse(fields: &str) -> HashMap<u32, Process> {
    let mut processes = HashMap::new();
    let mut current: Option<u32> = None;
    for line in fields.lines() {
        let Some((tag, value)) = line.split_at_checked(1) else {
            continue;
        };
        match tag {
            "p" => {
                current = value.parse().ok();
                if let Some(pid) = current {
                    processes.insert(
                        pid,
                        Process {
                            parent: 0,
                            command: String::new(),
                            cwd: None,
                        },
                    );
                }
            }
            "R" | "c" | "n" => {
                let Some(process) = current.and_then(|pid| processes.get_mut(&pid)) else {
                    continue;
                };
                match tag {
                    "R" => process.parent = value.parse().unwrap_or(0),
                    "c" => process.command = value.to_string(),
                    _ => process.cwd = Some(PathBuf::from(value)),
                }
            }
            _ => {}
        }
    }
    processes
}

#[cfg(test)]
mod tests {
    use super::{CwdTable, ancestors_of, parse};
    use std::path::Path;

    const LSOF: &str = "p10\nR1\nczsh\nfcwd\nn/work/ws\np11\nR10\ncclaude\nfcwd\nn/work/ws\np12\nR11\ncsh\nfcwd\nn/work/ws/sub\np13\nR1\ncnode\nfcwd\nn/work/ws/web\np14\nR1\ncvim\nfcwd\nn/work/ws-other\n";

    #[test]
    fn occupants_skip_ancestors_and_sibling_folders() {
        let processes = parse(LSOF);
        let ancestors = ancestors_of(12, &processes);
        assert_eq!(ancestors, [12, 11, 10]);
        let table = CwdTable {
            processes,
            ancestors,
        };
        let inside = table.occupants(Path::new("/work/ws"));
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].pid, 13);
        assert_eq!(inside[0].command, "node");
    }
}

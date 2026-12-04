use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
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
        let inside = |pid: &u32| {
            self.processes
                .get(pid)
                .and_then(|process| process.cwd.as_ref())
                .is_some_and(|cwd| cwd.starts_with(&folder))
        };
        let own = self.own_processes(self.ancestors.iter().rev().find(|pid| inside(pid)));
        let mut occupants: Vec<Occupant> = self
            .processes
            .iter()
            .filter(|(pid, _)| inside(pid) && !own.contains(pid))
            .map(|(pid, process)| Occupant {
                pid: *pid,
                command: process.command.clone(),
            })
            .collect();
        occupants.sort_by_key(|occupant| occupant.pid);
        occupants
    }

    // When cw runs inside the folder, as a session's own hook does, everything under the
    // session's outermost process there (its shell, the agent and the agent's helpers) is its own.
    fn own_processes(&self, root: Option<&u32>) -> HashSet<u32> {
        let mut own: HashSet<u32> = self.ancestors.iter().copied().collect();
        let Some(&root) = root else {
            return own;
        };
        let mut subtree = HashSet::new();
        let mut pending = vec![root];
        while let Some(parent) = pending.pop() {
            if subtree.insert(parent) {
                pending.extend(
                    self.processes
                        .iter()
                        .filter(|(_, process)| process.parent == parent)
                        .map(|(pid, _)| *pid),
                );
            }
        }
        own.extend(subtree);
        own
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

    const LSOF: &str = "p9\nR1\ncrex\nfcwd\nn/\np10\nR9\nczsh\nfcwd\nn/work/ws\np11\nR10\ncclaude\nfcwd\nn/work/ws\np12\nR11\ncsh\nfcwd\nn/work/ws/sub\np15\nR11\nccaffeinate\nfcwd\nn/work/ws\np13\nR9\ncnode\nfcwd\nn/work/ws/web\np14\nR1\ncvim\nfcwd\nn/work/ws-other\np20\nR1\ncoutside\nfcwd\nn/home\n";

    fn table_seen_from(pid: u32) -> CwdTable {
        let processes = parse(LSOF);
        let ancestors = ancestors_of(pid, &processes);
        CwdTable {
            processes,
            ancestors,
        }
    }

    fn occupant_pids(table: &CwdTable) -> Vec<u32> {
        table
            .occupants(Path::new("/work/ws"))
            .iter()
            .map(|occupant| occupant.pid)
            .collect()
    }

    #[test]
    fn inside_a_session_its_own_processes_are_not_occupants() {
        let table = table_seen_from(12);
        assert_eq!(table.ancestors, [12, 11, 10, 9]);
        assert_eq!(occupant_pids(&table), [13]);
    }

    #[test]
    fn from_outside_every_process_in_the_folder_is_an_occupant() {
        assert_eq!(occupant_pids(&table_seen_from(20)), [10, 11, 12, 13, 15]);
    }
}

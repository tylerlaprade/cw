use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const TERMINALS: [&str; 9] = [
    "zsh",
    "bash",
    "sh",
    "fish",
    "tmux",
    "tmux: server",
    "tmux: client",
    "screen",
    "zellij",
];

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
        let processes = read_processes()?;
        let ancestors = ancestors_of(std::process::id(), &processes);
        Ok(Self {
            processes,
            ancestors,
        })
    }

    pub fn occupants(&self, folder: &Path) -> Vec<Occupant> {
        let mut inside = self.everyone_in(folder);
        let session = |pid: &&u32| {
            !self.is_terminal(**pid) && inside.iter().any(|occupant| occupant.pid == **pid)
        };
        let own = self.own_processes(self.ancestors.iter().rev().find(session));
        inside.retain(|occupant| !own.contains(&occupant.pid));
        inside
    }

    pub fn everyone_in(&self, folder: &Path) -> Vec<Occupant> {
        let folder = folder
            .canonicalize()
            .unwrap_or_else(|_| folder.to_path_buf());
        let inside = |process: &Process| {
            process
                .cwd
                .as_ref()
                .is_some_and(|cwd| cwd.starts_with(&folder))
        };
        let mut occupants: Vec<Occupant> = self
            .processes
            .iter()
            .filter(|(pid, process)| inside(process) && !self.idle_terminal(**pid))
            .map(|(pid, process)| Occupant {
                pid: *pid,
                command: process.command.clone(),
            })
            .collect();
        occupants.sort_by_key(|occupant| occupant.pid);
        occupants
    }

    fn own_processes(&self, root: Option<&u32>) -> HashSet<u32> {
        let mut own: HashSet<u32> = self.ancestors.iter().copied().collect();
        if let Some(&root) = root {
            own.extend(self.subtree(root));
        }
        own
    }

    fn subtree(&self, root: u32) -> HashSet<u32> {
        let mut subtree = HashSet::new();
        let mut pending = vec![root];
        while let Some(parent) = pending.pop() {
            if subtree.insert(parent) {
                pending.extend(self.children(parent));
            }
        }
        subtree
    }

    fn children(&self, parent: u32) -> impl Iterator<Item = u32> + '_ {
        self.processes
            .iter()
            .filter(move |(_, process)| process.parent == parent)
            .map(|(pid, _)| *pid)
    }

    // A shell left open in a finished session's tab, with only its prompt worker
    // under it, is nobody working there.
    fn idle_terminal(&self, pid: u32) -> bool {
        self.subtree(pid)
            .iter()
            .all(|member| self.is_terminal(*member))
    }

    fn is_terminal(&self, pid: u32) -> bool {
        self.processes
            .get(&pid)
            .is_some_and(|process| TERMINALS.contains(&process.command.trim_start_matches('-')))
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

#[cfg(target_os = "macos")]
fn read_processes() -> Result<HashMap<u32, Process>> {
    use std::ffi::{CStr, c_int, c_void};
    use std::mem::{MaybeUninit, size_of};

    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    anyhow::ensure!(count > 0, "proc_listallpids could not count processes");
    let mut pids: Vec<libc::pid_t> = vec![0; usize::try_from(count)? + 64];
    let capacity = c_int::try_from(pids.len() * size_of::<libc::pid_t>())?;
    // SAFETY: the buffer holds `capacity` bytes of pid_t.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), capacity) };
    anyhow::ensure!(listed > 0, "proc_listallpids could not list processes");
    pids.truncate(usize::try_from(listed)?);

    let mut processes = HashMap::new();
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        let mut short = MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
        let short_size = c_int::try_from(size_of::<libc::proc_bsdshortinfo>())?;
        // SAFETY: the buffer is a proc_bsdshortinfo of exactly `short_size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                short.as_mut_ptr().cast::<c_void>(),
                short_size,
            )
        };
        if got != short_size {
            continue;
        }
        // SAFETY: proc_pidinfo filled the whole struct.
        let short = unsafe { short.assume_init() };
        // SAFETY: pbsi_comm is NUL-terminated within its array.
        let command = unsafe { CStr::from_ptr(short.pbsi_comm.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let mut paths = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
        let paths_size = c_int::try_from(size_of::<libc::proc_vnodepathinfo>())?;
        // SAFETY: the buffer is a proc_vnodepathinfo of exactly `paths_size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                paths.as_mut_ptr().cast::<c_void>(),
                paths_size,
            )
        };
        let cwd = (got == paths_size).then(|| {
            // SAFETY: proc_pidinfo filled the whole struct, and vip_path is a NUL-terminated path.
            let paths = unsafe { paths.assume_init() };
            let path = unsafe { CStr::from_ptr(paths.pvi_cdir.vip_path.as_ptr().cast()) };
            PathBuf::from(path.to_string_lossy().into_owned())
        });
        processes.insert(
            pid.unsigned_abs(),
            Process {
                parent: short.pbsi_ppid,
                command,
                cwd,
            },
        );
    }
    Ok(processes)
}

#[cfg(not(target_os = "macos"))]
fn read_processes() -> Result<HashMap<u32, Process>> {
    let mut processes = HashMap::new();
    for entry in std::fs::read_dir("/proc")?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let parent = stat[close + 1..]
            .split_whitespace()
            .nth(1)
            .and_then(|field| field.parse().ok())
            .unwrap_or(0);
        processes.insert(
            pid,
            Process {
                parent,
                command: stat[open + 1..close].to_string(),
                cwd: std::fs::read_link(entry.path().join("cwd")).ok(),
            },
        );
    }
    Ok(processes)
}

#[cfg(test)]
mod tests {
    use super::{CwdTable, Process, ancestors_of};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    const TREE: [(u32, u32, &str, &str); 10] = [
        (9, 1, "rex", "/"),
        (10, 9, "zsh", "/work/ws"),
        (16, 10, "zsh", "/work/ws"),
        (11, 10, "claude", "/work/ws"),
        (12, 11, "sh", "/work/ws/sub"),
        (15, 11, "caffeinate", "/work/ws"),
        (13, 9, "node", "/work/ws/web"),
        (14, 1, "vim", "/work/ws-other"),
        (17, 9, "-zsh", "/work/ws"),
        (20, 1, "outside", "/home"),
    ];

    fn table_seen_from(pid: u32, extra: &[(u32, u32, &str, &str)]) -> CwdTable {
        let processes: HashMap<u32, Process> = TREE
            .iter()
            .chain(extra)
            .map(|(pid, parent, command, cwd)| {
                (
                    *pid,
                    Process {
                        parent: *parent,
                        command: (*command).to_string(),
                        cwd: Some(PathBuf::from(cwd)),
                    },
                )
            })
            .collect();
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
        let table = table_seen_from(12, &[]);
        assert_eq!(table.ancestors, [12, 11, 10, 9]);
        assert_eq!(occupant_pids(&table), [13]);
    }

    #[test]
    fn a_job_left_running_by_the_shell_that_removes_is_an_occupant() {
        let removing = [
            (11, 1, "gone", "/elsewhere"),
            (18, 10, "node", "/work/ws"),
            (19, 10, "cw", "/work/ws"),
        ];
        assert_eq!(occupant_pids(&table_seen_from(19, &removing)), [13, 15, 18]);
    }

    #[test]
    fn another_pane_of_a_tmux_started_in_the_folder_is_an_occupant() {
        for server in ["tmux", "tmux: server"] {
            let panes = [
                (30, 1, server, "/work/ws"),
                (31, 30, "zsh", "/work/ws"),
                (32, 31, "cw", "/work/ws"),
                (33, 30, "zsh", "/work/ws"),
                (34, 33, "claude", "/work/ws"),
            ];
            assert_eq!(
                occupant_pids(&table_seen_from(32, &panes)),
                [10, 11, 13, 15, 33, 34]
            );
        }
    }

    #[test]
    fn a_tmux_with_only_prompts_in_it_occupies_nothing() {
        let detached = [
            (11, 1, "gone", "/elsewhere"),
            (30, 1, "tmux", "/work/ws"),
            (31, 30, "zsh", "/work/ws"),
            (32, 10, "tmux", "/work/ws"),
        ];
        assert_eq!(occupant_pids(&table_seen_from(20, &detached)), [13, 15]);
    }

    #[test]
    fn from_outside_a_running_agent_occupies_its_folder() {
        assert_eq!(occupant_pids(&table_seen_from(20, &[])), [10, 11, 13, 15]);
    }

    #[test]
    fn idle_shells_occupy_nothing_but_a_shell_running_a_program_does() {
        let finished = [(11, 1, "gone", "/elsewhere")];
        assert_eq!(occupant_pids(&table_seen_from(20, &finished)), [13, 15]);
        let editing = [(18, 17, "vim", "/work/ws")];
        assert_eq!(
            occupant_pids(&table_seen_from(20, &editing)),
            [10, 11, 13, 15, 17, 18]
        );
    }
}

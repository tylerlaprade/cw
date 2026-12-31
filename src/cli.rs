use crate::config::Config;
use crate::git::Repo;
use crate::{discard, land, removal, status, workspace};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "cw",
    version,
    about = "One git worktree per agent session, with a warm build folder, landing every commit on the base branch at once."
)]
pub struct Cli {
    /// Run as if cw started in this folder.
    #[arg(short = 'C', global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Make the workspace for a session, or reuse it, and print its folder.
    New {
        name: String,
        /// The agent session that owns the workspace: only that session gets it back,
        /// and a different session with the same name gets a fresh one.
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        #[arg(
            long,
            value_name = "BRANCH",
            help = "Use this branch on origin as the workspace's base"
        )]
        base: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Make a removed workspace again from its old folder.
    Restore {
        folder: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show this workspace's unlanded commits, uncommitted edits and last failed land.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// List this repository's workspaces, or with --all every workspace cw made on this machine.
    List {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            requires = "json",
            help = "Omit dirty, untracked and behind from the JSON workspace list"
        )]
        landing: bool,
        #[arg(
            long,
            conflicts_with = "landing",
            help = "Show the work cw remove --discard set aside, with its reason and date"
        )]
        discarded: bool,
    },
    /// Bring the tree up to the base branch on origin without touching uncommitted edits.
    Sync,
    /// Commit the paths, rebase onto the base branch on origin, run the gate, and push.
    Land {
        /// Commit message, as for git commit -m; repeat for more paragraphs.
        #[arg(short = 'm', value_name = "MESSAGE")]
        message: Vec<String>,
        /// Read the commit message from a file, or from stdin with -.
        #[arg(short = 'F', value_name = "FILE", conflicts_with = "message")]
        file: Option<PathBuf>,
        paths: Vec<PathBuf>,
    },
    /// Record why this workspace's current commits are held from landing.
    Hold { reason: String },
    /// Release this workspace's hold without landing.
    Unhold,
    /// Remove workspaces whose work has all landed and that nobody is in.
    Remove {
        names: Vec<String>,
        #[arg(
            long,
            requires = "because",
            help = "Remove one workspace whose commits will never land, saving them with the reason"
        )]
        discard: bool,
        #[arg(
            long,
            value_name = "REASON",
            requires = "discard",
            help = "Why the work will never land"
        )]
        because: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove every workspace of this repository that remove would remove.
    Cleanup {
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the effective configuration.
    Config,
}

pub enum Outcome {
    Done,
    Failed,
    Kept,
}

impl Outcome {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Done => ExitCode::SUCCESS,
            Self::Failed => ExitCode::from(1),
            Self::Kept => ExitCode::from(3),
        }
    }
}

pub fn run(cli: Cli) -> Result<Outcome> {
    let cwd = std::env::current_dir().context("reading the current folder")?;
    let start = cli.dir.map_or_else(|| cwd.clone(), |dir| cwd.join(dir));
    match cli.command {
        Command::New {
            name,
            session,
            base,
            json,
        } => {
            let repo = Repo::discover(&start)?;
            let made = workspace::new(&repo, &name, session.as_deref(), base)?;
            print_made(&made, json)?;
            Ok(Outcome::Done)
        }
        Command::Restore { folder, json } => {
            print_made(&workspace::restore(&start.join(folder))?, json)?;
            Ok(Outcome::Done)
        }
        Command::Status { json } => {
            let report = status::here(&start)?;
            if json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                print!("{}", report.describe());
            }
            Ok(Outcome::Done)
        }
        Command::List {
            all,
            json,
            landing,
            discarded,
        } => {
            let repos = if all {
                status::repos_seen()?
            } else {
                vec![Repo::discover(&start)?]
            };
            if discarded {
                list_discarded(&repos, json)?;
            } else {
                list_workspaces(&repos, json, landing)?;
            }
            Ok(Outcome::Done)
        }
        Command::Sync => {
            let repo = Repo::discover(&start)?;
            land::sync(&repo, &Config::load(&repo)?)
        }
        Command::Land {
            message,
            file,
            paths,
        } => {
            let repo = Repo::discover(&start)?;
            let commit = land::Commit {
                messages: message,
                message_file: file.map(|file| {
                    if file.as_os_str() == "-" {
                        file
                    } else {
                        start.join(file)
                    }
                }),
                paths: paths.iter().map(|path| start.join(path)).collect(),
            };
            land::land(&repo, &commit)
        }
        Command::Hold { reason } => {
            let repo = Repo::discover(&start)?;
            let mut workspace = workspace::current(&repo)?
                .context("cw hold runs inside a workspace made by cw new")?;
            workspace.hold_land(&reason)?;
            Ok(Outcome::Done)
        }
        Command::Unhold => {
            let repo = Repo::discover(&start)?;
            let mut workspace = workspace::current(&repo)?
                .context("cw unhold runs inside a workspace made by cw new")?;
            workspace.release_land_hold()?;
            Ok(Outcome::Done)
        }
        Command::Remove {
            names,
            discard: _,
            because,
            dry_run,
        } => {
            let because = because.as_deref().map(discard::reason).transpose()?;
            ensure!(
                because.is_none() || names.len() == 1,
                "cw remove --discard needs the name of one workspace"
            );
            let repo = Repo::discover(&start)?;
            let _turn = workspace::lock(&repo)?;
            let targets = workspace::targets(&repo, &names)?;
            let config = Config::load(&repo)?;
            removal::remove(&repo, &config, &targets, because.as_deref(), dry_run)
        }
        Command::Cleanup { dry_run } => {
            let repo = Repo::discover(&start)?;
            let _turn = workspace::lock(&repo)?;
            let targets = workspace::all(&repo)?;
            removal::remove(&repo, &Config::load(&repo)?, &targets, None, dry_run)?;
            if !dry_run {
                removal::sweep_removed(&repo)?;
            }
            Ok(Outcome::Done)
        }
        Command::Config => {
            let repo = Repo::discover(&start)?;
            let config = Config::load(&repo)?;
            print!("{}", config.describe(&repo)?);
            Ok(Outcome::Done)
        }
    }
}

fn list_workspaces(repos: &[Repo], json: bool, landing: bool) -> Result<()> {
    let mut reports = Vec::new();
    for repo in repos {
        reports.extend(status::of_repo(repo, landing)?);
    }
    if json {
        println!("{}", serde_json::to_string(&reports)?);
        return Ok(());
    }
    for report in &reports {
        print!("{}", report.describe());
    }
    let mut set_aside = 0;
    for repo in repos {
        set_aside += discard::count(repo)?;
    }
    if set_aside > 0 {
        println!("{set_aside} discarded; cw list --discarded shows why and what was in them");
    }
    Ok(())
}

fn list_discarded(repos: &[Repo], json: bool) -> Result<()> {
    let mut found = Vec::new();
    for repo in repos {
        found.extend(discard::of_repo(repo)?);
    }
    if json {
        println!("{}", serde_json::to_string(&found)?);
        return Ok(());
    }
    for discarded in &found {
        print!("{}", discarded.describe());
    }
    Ok(())
}

fn print_made(made: &workspace::Made, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(made)?);
    } else {
        println!("{}", made.path.display());
    }
    Ok(())
}

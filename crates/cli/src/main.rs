use anstream::{eprintln, print, println};
use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use foldback_core::{
    actions,
    compare::{Side, Verdict, compare},
    git,
    git::Since,
    journal::{Journal, State},
    listing::{Kind, natural_cmp},
    ops::{Clash, Progress},
    paths::human_size,
    reclaim, rename, search, size,
};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// File operations you can take back, and folders as they were at any commit.
#[derive(Parser)]
#[command(name = "fb", version, arg_required_else_help = true)]
struct Cli {
    /// Print JSON instead of text
    #[arg(long, global = true)]
    json: bool,
    /// Who is doing this, as shown in the log (for scripts and agents)
    #[arg(long, global = true, env = "FOLDBACK_BY", default_value = "cli", value_name = "NAME")]
    by: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Delete files and folders into the vault
    Rm {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Move or rename
    Mv(Transfer),
    /// Copy files and folders
    Cp(Transfer),
    /// Rename many files with a pattern. Shows a preview unless --yes is given
    Rename {
        find: String,
        /// May use {n}, {n:3} and {ext}, and $1 with --regex
        replace: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[arg(short = 'E', long)]
        regex: bool,
        #[arg(short, long)]
        yes: bool,
    },
    /// Take back the last operation, or a numbered one from `fb log`
    Undo {
        id: Option<u64>,
        /// Undo a copy even if it was edited since. The edits go to the vault
        #[arg(long)]
        force: bool,
    },
    /// Bring back what was just undone
    Redo,
    /// List recent operations from the app and the command line
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        count: usize,
    },
    /// List a folder, or print a file, as it was at a commit, tag or branch
    At { rev: String, path: Option<PathBuf> },
    /// Bring a file or folder back from a commit. Uncommitted changes go to the vault
    Restore { rev: String, path: PathBuf },
    /// List files that were deleted at some point, with the command that brings each one back
    Deleted {
        /// Only paths that match, fuzzily
        query: Option<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        count: usize,
    },
    /// Print the SHA-256 of files
    Hash {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Take tracked files back to what Git has staged. Unlike git restore, undo works
    Discard {
        #[arg(default_value = ".")]
        paths: Vec<PathBuf>,
    },
    /// Compare two folders. Either can be REV:PATH, such as main:src
    Compare { left: String, right: String },
    /// Unpack a zip or tar archive into one new folder
    Extract { archive: PathBuf },
    /// Pack files that share a folder into a new zip beside them
    Zip {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Find repositories with work that exists only on this machine
    Repos {
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Include repositories with nothing at risk
        #[arg(short, long)]
        all: bool,
        #[arg(long, default_value_t = 5)]
        depth: usize,
    },
    /// Find build output, and delete it with --yes
    Reclaim {
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Only projects untouched for this many days
        #[arg(long, default_value_t = 0, value_name = "DAYS")]
        idle: u64,
        /// Delete for good. This is the one thing undo cannot take back
        #[arg(short, long)]
        yes: bool,
    },
    /// Empty the vault of operations older than some days
    Purge {
        #[arg(long, default_value_t = 30, value_name = "DAYS")]
        older_than: u64,
    },
}

#[derive(Args)]
struct Transfer {
    /// One or more sources, then the destination
    #[arg(required = true, num_args = 2..)]
    paths: Vec<PathBuf>,
    /// Replace what is in the way. Undo brings it back
    #[arg(short, long, conflicts_with_all = ["keep_both", "skip"])]
    force: bool,
    /// Number the new file when the name is taken
    #[arg(short, long)]
    keep_both: bool,
    /// Leave out files whose name is taken
    #[arg(short, long, conflicts_with = "keep_both")]
    skip: bool,
}

impl Transfer {
    fn clash(&self) -> Clash {
        match (self.force, self.keep_both, self.skip) {
            (true, ..) => Clash::Replace,
            (_, true, _) => Clash::KeepBoth,
            (.., true) => Clash::Skip,
            _ => Clash::Refuse,
        }
    }
}

const DIM: Style = Style::new().dimmed();
const BOLD: Style = Style::new().bold();
const RED: Style = AnsiColor::Red.on_default();
const YELLOW: Style = AnsiColor::Yellow.on_default();
const GREEN: Style = AnsiColor::Green.on_default();

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        if cli.json {
            println!("{}", serde_json::json!({ "error": format!("{e:#}") }));
        } else {
            eprintln!("{RED}fb:{RED:#} {e:#}");
        }
        std::process::exit(1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let journal = Journal::open(&cli.by)?;
    let quiet = Progress::default();
    match &cli.cmd {
        Cmd::Rm { paths } => done(cli, &journal, actions::trash(&journal, paths, &quiet)?),
        Cmd::Mv(t) => transfer(cli, &journal, t, true),
        Cmd::Cp(t) => transfer(cli, &journal, t, false),
        Cmd::Rename { find, replace, paths, regex, yes } => {
            let pattern =
                rename::Pattern { find: find.clone(), replace: replace.clone(), regex: *regex, ..Default::default() };
            let plans = rename::preview(paths, &pattern)?;
            if *yes {
                return done(cli, &journal, actions::rename_all(&journal, &plans)?);
            }
            for p in plans.iter().filter(|p| p.changes()) {
                let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let note = p.problem.map(|w| format!("  {RED}{w}{RED:#}")).unwrap_or_default();
                println!("{} -> {BOLD}{}{BOLD:#}{note}", name(&p.from), name(&p.to));
            }
            println!("{DIM}Nothing renamed yet. Add --yes to go ahead.{DIM:#}");
            Ok(())
        }
        Cmd::Undo { id, force } => report(cli, "Undid", &journal.undo(*id, *force)?),
        Cmd::Redo => report(cli, "Redid", &journal.redo()?),
        Cmd::Log { count } => log(cli, &journal, *count),
        Cmd::At { rev, path } => at(cli, rev, path.as_deref()),
        Cmd::Restore { rev, path } => {
            let (root, rel) = in_repo(path)?;
            let commit = git::resolve(&root, rev)?;
            done(cli, &journal, actions::restore(&journal, &root, &commit.id, &rel, &quiet)?)
        }
        Cmd::Deleted { query, count } => deleted(cli, query.as_deref().unwrap_or(""), *count),
        Cmd::Hash { paths } => {
            for p in paths {
                let sum = size::sha256(p, &quiet)?;
                if cli.json {
                    println!("{}", serde_json::json!({ "path": p, "sha256": sum }));
                } else {
                    println!("{sum}  {}", p.display());
                }
            }
            Ok(())
        }
        Cmd::Discard { paths } => {
            let (root, _) = in_repo(&paths[0])?;
            let inside = |p: &PathBuf| in_repo(p).map(|(_, rel)| root.join(rel));
            let paths = paths.iter().map(inside).collect::<Result<Vec<_>>>()?;
            done(cli, &journal, actions::discard(&journal, &root, &paths, &quiet)?)
        }
        Cmd::Compare { left, right } => compare_sides(cli, left, right),
        Cmd::Extract { archive } => done(cli, &journal, actions::extract(&journal, archive, &quiet)?),
        Cmd::Zip { paths } => done(cli, &journal, actions::compress(&journal, paths, &quiet)?),
        Cmd::Repos { root, all, depth } => repos(cli, root, *all, *depth),
        Cmd::Reclaim { root, idle, yes } => reclaim(cli, &journal, root, *idle, *yes),
        Cmd::Purge { older_than } => {
            let freed = journal.purge(Duration::from_secs(older_than * 86_400))?;
            if cli.json {
                println!("{}", serde_json::json!({ "freed": freed }));
            } else {
                println!("Freed {}", human_size(freed));
            }
            Ok(())
        }
    }
}

fn transfer(cli: &Cli, journal: &Journal, t: &Transfer, moving: bool) -> Result<()> {
    let (dest, sources) = t.paths.split_last().context("a destination is needed")?;
    let quiet = Progress::default();
    if !dest.is_dir() {
        // `fb mv old new`, where the last name is the new name rather than a folder.
        let [from] = sources else { bail!("{} is not a folder", dest.display()) };
        let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let id = actions::transfer_as(
            journal,
            from,
            &parent.join(dest.file_name().context("no name given")?),
            moving,
            t.clash(),
            &quiet,
        )?;
        return done(cli, journal, id);
    }
    let act = if moving { actions::move_to } else { actions::copy };
    done(cli, journal, act(journal, sources, dest, t.clash(), &quiet)?)
}

fn done(cli: &Cli, journal: &Journal, id: u64) -> Result<()> {
    let op = journal.ops()?.into_iter().find(|o| o.id == id).context("the operation was not logged")?;
    if cli.json {
        println!("{}", serde_json::to_string(&op)?);
    } else {
        println!("{}  {DIM}(fb undo {id}){DIM:#}", op.title);
    }
    Ok(())
}

fn report(cli: &Cli, verb: &str, op: &foldback_core::journal::Op) -> Result<()> {
    if cli.json {
        println!("{}", serde_json::to_string(op)?);
    } else {
        println!("{verb} #{}: {}", op.id, op.title);
    }
    Ok(())
}

fn log(cli: &Cli, journal: &Journal, count: usize) -> Result<()> {
    let ops = journal.ops()?;
    let recent = &ops[ops.len().saturating_sub(count)..];
    if cli.json {
        println!("{}", serde_json::to_string(recent)?);
        return Ok(());
    }
    if recent.is_empty() {
        println!("Nothing yet. Operations from the app and from fb show up here.");
    }
    for op in recent.iter().rev() {
        let (style, state) = match op.state {
            State::Applied => (GREEN, ""),
            State::Undone => (DIM, "undone"),
            State::Failed => (DIM, "failed, put back"),
            State::Interrupted => (RED, "interrupted, undo to clean up"),
            State::Purged => (DIM, "purged"),
            State::Permanent => (DIM, "permanent"),
        };
        let when = ago(foldback_core::git::system_time(op.at as i64));
        println!("{style}{:>5}{style:#}  {}  {DIM}{when}, {}{DIM:#} {YELLOW}{state}{YELLOW:#}", op.id, op.title, op.by);
    }
    Ok(())
}

/// Works for paths that no longer exist, which is the point of looking back.
fn in_repo(path: &Path) -> Result<(PathBuf, PathBuf)> {
    let abs = std::path::absolute(path)?;
    let here = abs.ancestors().find(|a| a.is_dir()).context("no such folder")?;
    // Git reports the resolved root, so resolve links here too.
    let tail = abs.strip_prefix(here)?;
    let abs = plain(here.canonicalize()?).join(tail);
    let root = git::root_of(here).with_context(|| format!("{} is not in a Git repository", path.display()))?;
    let rel = abs.strip_prefix(plain(root.canonicalize()?))?.to_path_buf();
    Ok((root, rel.components().filter(|c| c.as_os_str() != ".").collect()))
}

/// Windows spells resolved paths `\\?\C:\...`, which nothing else does.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|s| !s.starts_with("UNC")) {
        Some(s) => s.into(),
        None => p,
    }
}

fn at(cli: &Cli, rev: &str, path: Option<&Path>) -> Result<()> {
    let (root, rel) = in_repo(path.unwrap_or(Path::new(".")))?;
    let commit = git::resolve(&root, rev)?;
    let snap = git::snapshot(&root).ok();
    let Ok(mut list) = git::list_at(&root, &commit.id, &rel, snap.as_ref()) else {
        let bytes = git::read_at(&root, &commit.id, &rel)
            .with_context(|| format!("{} did not exist at {}", rel.display(), commit.short()))?;
        std::io::stdout().write_all(&bytes)?;
        return Ok(());
    };
    if cli.json {
        println!("{}", serde_json::json!({ "commit": commit, "entries": list }));
        return Ok(());
    }
    list.sort_by(|a, b| {
        b.entry.enterable.cmp(&a.entry.enterable).then_with(|| natural_cmp(&a.entry.name, &b.entry.name))
    });
    eprintln!("{DIM}{} {} ({}){DIM:#}", commit.short(), commit.summary, ago(git::system_time(commit.at)));
    for e in list {
        let slash = if e.entry.kind == Kind::Dir { "/" } else { "" };
        let (style, note) = match e.since {
            Since::Same => (Style::new(), ""),
            Since::Changed => (YELLOW, "  changed since"),
            Since::Gone => (RED, "  gone now"),
        };
        println!("{style}{}{slash}{style:#}{DIM}{note}{DIM:#}", e.entry.name);
    }
    Ok(())
}

/// A folder on disk, or `REV:PATH` with the path counted from the repository root, as in Git.
fn side(text: &str) -> Result<Side> {
    if Path::new(text).is_dir() {
        return Ok(Side::Disk(text.into()));
    }
    let (rev, rel) = text.split_once(':').with_context(|| format!("there is no folder {text}"))?;
    let (root, _) = in_repo(Path::new("."))?;
    Ok(Side::Past { id: git::resolve(&root, rev)?.id, root, rel: rel.trim_matches('/').into() })
}

fn compare_sides(cli: &Cli, left: &str, right: &str) -> Result<()> {
    let verdicts = compare(&side(left)?, &side(right)?, &|| true)?;
    if cli.json {
        println!("{}", serde_json::to_string(&verdicts)?);
        return Ok(());
    }
    let mut same = 0;
    for (name, v) in &verdicts {
        match v {
            Verdict::Same => same += 1,
            Verdict::Differs => println!("{YELLOW}differs{YELLOW:#}     {name}"),
            Verdict::Left => println!("{RED}only left{RED:#}   {name}"),
            Verdict::Right => println!("{GREEN}only right{GREEN:#}  {name}"),
        }
    }
    println!("{DIM}{same} the same{DIM:#}");
    Ok(())
}

fn deleted(cli: &Cli, query: &str, count: usize) -> Result<()> {
    let (root, _) = in_repo(Path::new("."))?;
    let all = git::deleted(&root, usize::MAX, &|| true)?;
    let names: Vec<String> = all.iter().map(|d| d.path.to_string_lossy().replace('\\', "/")).collect();
    let hits = search::fuzzy(&names, query, count);
    let rows: Vec<_> =
        hits.iter().filter_map(|h| names.iter().position(|n| n == *h)).map(|i| (&names[i], &all[i])).collect();
    if cli.json {
        println!("{}", serde_json::to_string(&rows.iter().map(|r| r.1).collect::<Vec<_>>())?);
        return Ok(());
    }
    for (name, d) in &rows {
        println!("{RED}{name}{RED:#}");
        println!("  {DIM}deleted {} in \"{}\"{DIM:#}", ago(git::system_time(d.by.at)), d.by.summary);
        println!("  {DIM}fb restore {} {name}{DIM:#}", d.last.short());
    }
    println!("{DIM}{} of {} deleted files shown, from the repository root{DIM:#}", rows.len(), all.len());
    Ok(())
}

fn repos(cli: &Cli, root: &Path, all: bool, depth: usize) -> Result<()> {
    let root = plain(root.canonicalize().with_context(|| root.display().to_string())?);
    let mut rows: Vec<_> = git::find_repos(&root, depth).iter().filter_map(|r| git::summarize(r).ok()).collect();
    let total = rows.len();
    rows.retain(|r| all || r.at_risk());
    if cli.json {
        println!("{}", serde_json::to_string(&rows)?);
        return Ok(());
    }
    let width = rows.iter().map(|r| shown(&r.path, &root).chars().count()).max().unwrap_or(0);
    for r in &rows {
        let mut notes = Vec::new();
        if r.changed > 0 {
            notes.push(format!("{YELLOW}{} uncommitted{YELLOW:#}", r.changed));
        }
        if r.unpushed > 0 {
            let what = match (r.has_remote, r.unpushed) {
                (true, _) => "unpushed",
                (false, 1) => "commit, no remote",
                (false, _) => "commits, no remote",
            };
            notes.push(format!("{RED}{} {what}{RED:#}", r.unpushed));
        }
        if r.stashes > 0 {
            notes.push(format!("{} stashed", r.stashes));
        }
        println!("{BOLD}{:width$}{BOLD:#}  {}", shown(&r.path, &root), notes.join(", "));
    }
    println!("{DIM}{} of {total} repositories shown{DIM:#}", rows.len());
    Ok(())
}

fn shown(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(p) if !p.as_os_str().is_empty() => p.display().to_string(),
        _ => path.display().to_string(),
    }
}

fn reclaim(cli: &Cli, journal: &Journal, root: &Path, idle: u64, yes: bool) -> Result<()> {
    let root = plain(root.canonicalize().with_context(|| root.display().to_string())?);
    let mut found = reclaim::scan(&root, &|| true);
    found.retain(|j| j.idle_days >= idle);
    let (ok, kept): (Vec<_>, Vec<_>) = found.into_iter().partition(|j| j.blocked.is_none());
    let total: u64 = ok.iter().map(|j| j.bytes).sum();
    if yes {
        let (freed, refused) = actions::reclaim(journal, &ok);
        let refused: Vec<String> = refused.iter().map(ToString::to_string).collect();
        if cli.json {
            println!("{}", serde_json::json!({ "freed": freed, "refused": refused }));
        } else {
            refused.iter().for_each(|r| eprintln!("{RED}kept{RED:#} {r}"));
            println!("Freed {}", human_size(freed));
        }
        return Ok(());
    }
    if cli.json {
        println!("{}", serde_json::json!({ "reclaimable": total, "found": ok, "kept": kept }));
        return Ok(());
    }
    for j in &ok {
        println!(
            "{BOLD}{:>8}{BOLD:#}  {}  {DIM}{}, idle {} days{DIM:#}",
            human_size(j.bytes),
            shown(&j.path, &root),
            j.what,
            j.idle_days
        );
    }
    for j in &kept {
        println!("{YELLOW}{:>8}{YELLOW:#}  {}  {}", "keep", shown(&j.path, &root), j.blocked.as_deref().unwrap_or(""));
    }
    print!("{} can be rebuilt.", human_size(total));
    if total > 0 && std::io::stdout().is_terminal() {
        print!(" Delete it for good with --yes.");
    }
    println!();
    Ok(())
}

fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    let (n, unit) = match s {
        0..60 => return "just now".into(),
        60..3600 => (s / 60, "minute"),
        3600..86_400 => (s / 3600, "hour"),
        86_400..2_592_000 => (s / 86_400, "day"),
        2_592_000..31_536_000 => (s / 2_592_000, "month"),
        _ => (s / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

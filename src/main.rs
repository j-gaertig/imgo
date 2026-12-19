mod cache;
mod config;
mod download;
mod menu;
mod naming;
mod releases;
mod source;
mod store;
mod ui;
mod verify;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand, error::ErrorKind};

use crate::{
    source::Source,
    store::{Store, Target},
    verify::Checks,
};

const HELP: &str = "{usage}\n{about}\n\n{options}";

#[derive(Parser)]
#[command(
    version,
    disable_help_flag = true,
    arg_required_else_help = true,
    override_help = "\
imgo  Manage AppImages

  install SOURCE          Install from a file, URL or project
  update [NAME] [SOURCE]  Review and apply updates
  repair [NAME]           Refresh shortcuts without downloading updates
  list [NAME]             List packages and versions
  info NAME               Show package details
  uninstall NAME          Remove a package and its shortcuts
  help [COMMAND]          Show command options

Examples
  imgo install ./MyTool.AppImage
  imgo install owner/repo --pre
  imgo update --all
  imgo list --versions

Options
  -y, --yes      Skip confirmation for install, update and uninstall
  -q, --quiet    Hide download progress and success messages
      --root     Override the package directory
  -h, --help     Show help
  -V, --version  Show version"
)]
struct Cli {
    /// Override the package directory
    #[arg(
        long,
        global = true,
        env = "IMGO_HOME",
        hide_env = true,
        value_name = "PATH",
        display_order = 91
    )]
    root: Option<PathBuf>,
    /// Hide download progress and success messages
    #[arg(short, long, global = true, display_order = 90)]
    quiet: bool,
    /// Show help
    #[arg(short, long, global = true, action = clap::ArgAction::Help, display_order = 99)]
    help: Option<bool>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Install from a file, URL, owner/repo or gitlab:group/project.
    #[command(help_template = HELP, override_usage = "imgo install SOURCE [OPTIONS]")]
    Install {
        source: String,
        /// Set the package name
        #[arg(short, long)]
        name: Option<String>,
        /// Install without confirmation
        #[arg(short, long, display_order = 89)]
        yes: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Check online packages. For local packages, use imgo update NAME FILE.
    #[command(help_template = HELP, override_usage = "imgo update [NAME] [SOURCE] [OPTIONS]")]
    Update {
        /// Installed package name or a new local AppImage
        name: Option<String>,
        /// New file or source (defaults to the saved source)
        source: Option<String>,
        /// Check all online packages (default without NAME)
        #[arg(long, conflicts_with_all = ["name", "source", "pre", "stable", "asset", "tag", "Checks"])]
        all: bool,
        /// Preview changes without installing
        #[arg(long, conflicts_with = "yes")]
        check: bool,
        /// Update without confirmation
        #[arg(short, long, display_order = 89)]
        yes: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Verify installed files and refresh menu entries and commands offline.
    #[command(help_template = HELP, override_usage = "imgo repair [NAME] [OPTIONS]")]
    Repair {
        /// Installed package name (default: all packages)
        name: Option<String>,
    },
    /// List all packages or a single package.
    #[command(help_template = HELP, override_usage = "imgo list [NAME] [OPTIONS]")]
    List {
        /// Package name or, with --versions, a project (owner/repo)
        name: Option<String>,
        /// Show releases for a package or owner/repo
        #[arg(long, short = 'v')]
        versions: bool,
        /// Show absolute AppImage paths
        #[arg(long, short = 'p')]
        paths: bool,
        /// Releases per package (default: 10)
        #[arg(
            long,
            default_value_t = 10,
            hide_default_value = true,
            requires = "versions",
            value_name = "COUNT"
        )]
        limit: usize,
    },
    /// Show the source, version, path and verification details.
    #[command(help_template = HELP, override_usage = "imgo info NAME [OPTIONS]")]
    Info {
        name: String,
        /// Print the full metadata as JSON
        #[arg(long)]
        json: bool,
    },
    /// Delete the package directory, its contents, the menu entry and the command.
    #[command(help_template = HELP, override_usage = "imgo uninstall NAME [OPTIONS]")]
    Uninstall {
        name: String,
        /// Uninstall without confirmation
        #[arg(short, long, display_order = 89)]
        yes: bool,
    },
}

#[derive(Args, Default, PartialEq)]
struct Options {
    /// Include pre-releases in this and future updates
    #[arg(long, alias = "prerelease", conflicts_with = "stable")]
    pre: bool,
    /// Use stable releases only, including for future updates
    #[arg(long)]
    stable: bool,
    /// Filter asset filenames and save the filter
    #[arg(long, value_name = "TEXT")]
    asset: Option<String>,
    /// Use a specific release tag this time only
    #[arg(long)]
    tag: Option<String>,
    #[command(flatten)]
    checks: Checks,
}

fn run(cli: Cli) -> Result<()> {
    let config = config::Config::load()?;
    let store = Store::new(
        config.package_root(cli.root)?,
        cli.quiet,
        config.prerelease,
        config.progress,
    );
    match cli.command {
        Command::Install {
            source,
            name,
            yes,
            options,
        } => store.install(name, Source::parse(&source)?, &options, yes),
        Command::Update {
            name: None,
            check,
            yes,
            options,
            ..
        } => {
            ensure!(
                options == Options::default(),
                "These options require a package name: imgo update NAME"
            );
            store.update(Target::Online, &options, check, yes)
        }
        Command::Update {
            name: Some(name),
            source,
            check,
            yes,
            options,
            ..
        } => {
            let (name, source) = if source.is_none()
                && (name.contains('/') || name.to_ascii_lowercase().ends_with(".appimage"))
                && Path::new(&name).is_file()
            {
                let filename = Path::new(&name).file_name().unwrap().to_string_lossy();
                (naming::infer_name(&filename)?, Some(name))
            } else {
                (name, source)
            };
            let source = source.as_deref().map(Source::parse).transpose()?;
            store.update(Target::One(name, source), &options, check, yes)
        }
        Command::Repair { name } => store.repair(name),
        Command::List {
            name,
            versions,
            paths,
            limit,
        } => store.list(name, versions, paths, limit),
        Command::Info { name, json } => store.info(&name, json),
        Command::Uninstall { name, yes } => store.uninstall(&name, yes),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) if err.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            print!("{err}");
            return ExitCode::SUCCESS;
        }
        Err(err) if !err.use_stderr() => err.exit(),
        Err(err) => {
            ui::argument_error(&err);
            return ExitCode::from(2);
        }
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            ui::error(&format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

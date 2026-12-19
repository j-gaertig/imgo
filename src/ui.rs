use std::{
    env,
    io::{self, IsTerminal, Write},
    time::Duration,
};

use clap::error::{ContextKind, ErrorKind};
use indicatif::{ProgressBar, ProgressFinish, ProgressStyle};

#[derive(Clone, Copy)]
pub enum Action {
    Install,
    Update,
    Uninstall,
}

impl Action {
    pub fn confirm(self, yes: bool, preview: impl FnOnce()) -> io::Result<bool> {
        if yes {
            return Ok(true);
        }
        preview();
        let question = match self {
            Self::Install => "Install?",
            Self::Update => "Update?",
            Self::Uninstall => "Uninstall?",
        };
        let accent = if matches!(self, Self::Uninstall) {
            "1;31"
        } else {
            "1;36"
        };
        print!("\n{} [Y/n] ", style(question, accent));
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !io::stdin().is_terminal() {
            println!();
        }
        // Enter confirms, but EOF must never approve a change.
        let confirmed = matches!(answer.as_str(), "\n" | "\r\n")
            || matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        if !confirmed {
            println!("Cancelled.");
        }
        Ok(confirmed)
    }

    pub fn success(self, quiet: bool, name: &str, version: &str) {
        if quiet {
            return;
        }
        let action = match self {
            Self::Install => "Installed",
            Self::Update => "Updated",
            Self::Uninstall => "Uninstalled",
        };
        println!("{}  {name} {}", style(action, "1;32"), clean(version));
    }
}

// Remote asset names and version strings should never control the terminal.
pub fn clean(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn style(text: &str, code: &str) -> String {
    if color(io::stdout().is_terminal()) {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

pub fn heading(text: &str) {
    println!("{}", style(&clean(text), "1;36"));
}

pub fn field(label: &str, value: &str) {
    println!("  {}  {}", style(&format!("{label:<8}"), "2"), clean(value));
}

pub fn row(text: &str) {
    println!("  {}", clean(text.trim_end()));
}

pub fn note(message: &str) {
    println!("  {}", style(&clean(message), "2"));
}

pub fn empty() {
    println!("No packages installed. Start with: imgo install SOURCE");
}

pub fn argument_error(err: &clap::Error) {
    let context = |key| err.get(key).map(ToString::to_string).unwrap_or_default();
    let arg = context(ContextKind::InvalidArg);
    let value = context(ContextKind::InvalidValue);
    let message = match err.kind() {
        ErrorKind::InvalidSubcommand => format!(
            "Unknown command: {}",
            context(ContextKind::InvalidSubcommand)
        ),
        ErrorKind::MissingRequiredArgument => format!("Missing argument: {arg}"),
        ErrorKind::UnknownArgument => format!("Unknown argument: {arg}"),
        ErrorKind::ArgumentConflict => format!(
            "Cannot combine {arg} with {}",
            context(ContextKind::PriorArg)
        ),
        ErrorKind::InvalidValue | ErrorKind::ValueValidation if value.is_empty() => {
            format!("Missing value for {arg}")
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            if arg.starts_with("--sha256") {
                "SHA-256 must contain 64 hexadecimal digits.".to_owned()
            } else {
                format!("Invalid value for {arg}: {value}")
            }
        }
        _ => format!("Invalid input: {arg}"),
    };
    error(&message);
    if let Some(suggestion) = err
        .get(ContextKind::SuggestedSubcommand)
        .or_else(|| err.get(ContextKind::SuggestedArg))
    {
        eprintln!("  Did you mean {}?", clean(&suggestion.to_string()));
    } else {
        eprintln!("  Help: imgo help");
    }
}

pub fn warning(message: &str) {
    diagnostic("Warning", "33", message);
}

fn diagnostic(label: &str, code: &str, message: &str) {
    let message = clean(message);
    if color(io::stderr().is_terminal()) {
        eprintln!("\x1b[1;{code}m{label}\x1b[0m  {message}");
    } else {
        eprintln!("{label}  {message}");
    }
}

pub fn error(message: &str) {
    diagnostic("Error", "31", message);
}

fn color(terminal: bool) -> bool {
    terminal && env::var_os("NO_COLOR").is_none() && env::var("TERM").as_deref() != Ok("dumb")
}

pub fn download(name: &str, size: Option<u64>, enabled: bool) -> ProgressBar {
    if !enabled
        || !io::stderr().is_terminal()
        || !io::stdout().is_terminal()
        || env::var("TERM").as_deref() == Ok("dumb")
    {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::new_spinner().with_finish(ProgressFinish::AndClear);
    bar.set_message(name.to_owned());
    let template = if let Some(size) = size {
        bar.set_length(size);
        "{msg}  [{bar:18}] {percent:>3}%  {binary_bytes}"
    } else {
        "{spinner}  {msg}  {binary_bytes}"
    };
    bar.set_style(
        ProgressStyle::with_template(template)
            .unwrap()
            .progress_chars("=> "),
    );
    bar.enable_steady_tick(Duration::from_millis(90));
    bar
}

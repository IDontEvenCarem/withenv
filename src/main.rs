#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Maximum allowed `.env` file size (10 MiB) to prevent accidental OOM
/// if a user passes a large binary or data file instead of an env file.
const MAX_ENV_FILE_SIZE: usize = 10 * 1024 * 1024;

/// Core environment variables preserved when `-i` (`--ignore-environment`) is used.
const CORE_ENV_VARS: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TERM", "TMPDIR", "LANG", "LC_ALL",
];

const EXIT_ENV_ERROR: u8 = 1;
const EXIT_USAGE_ERROR: u8 = 2;
const EXIT_CANNOT_EXEC: u8 = 126;
const EXIT_NOT_FOUND: u8 = 127;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvMode {
    /// Inherit parent environment; `.env` values override existing variables.
    Override,
    /// `-n`: Inherit parent environment; `.env` values do not override existing variables.
    NoOverride,
    /// `-i`: Clear parent environment except `CORE_ENV_VARS`, then apply `.env`.
    KeepCore,
    /// `-I`: Clear entire parent environment, then apply `.env`.
    ClearAll,
}

impl EnvMode {
    fn flag_name(self) -> &'static str {
        match self {
            EnvMode::Override => "default",
            EnvMode::NoOverride => "-n/--no-override",
            EnvMode::KeepCore => "-i/--ignore-environment",
            EnvMode::ClearAll => "-I/--ignore-all-environment",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Config {
    mode: EnvMode,
    env_file: PathBuf,
    command: OsString,
    args: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Run(Config),
    Help,
    Version,
}

#[derive(Debug, PartialEq, Eq)]
enum CliError {
    MissingEnvFile,
    MissingCommand,
    UnknownOption(String),
    ConflictingModes(EnvMode, EnvMode),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::MissingEnvFile => write!(f, "missing <ENV_FILE> argument"),
            CliError::MissingCommand => write!(f, "missing <COMMAND> to execute"),
            CliError::UnknownOption(opt) => write!(f, "unknown option '{opt}'"),
            CliError::ConflictingModes(a, b) => {
                write!(
                    f,
                    "cannot use {} and {} together",
                    a.flag_name(),
                    b.flag_name()
                )
            }
        }
    }
}

fn main() -> ExitCode {
    let action = match parse_args(env::args_os()) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("withenv: {err}");
            eprintln!("Try 'withenv --help' for usage information.");
            return ExitCode::from(EXIT_USAGE_ERROR);
        }
    };

    let config = match action {
        Action::Help => {
            print_help();
            return ExitCode::SUCCESS;
        }
        Action::Version => {
            println!("withenv {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Action::Run(cfg) => cfg,
    };

    let envs = match load_env_file(&config.env_file) {
        Ok(envs) => envs,
        Err(err) => {
            eprintln!("withenv: {err}");
            return ExitCode::from(EXIT_ENV_ERROR);
        }
    };

    let mut cmd = build_command(&config, envs);
    let err = cmd.exec();

    eprintln!(
        "withenv: failed to execute '{}': {err}",
        Path::new(&config.command).display()
    );
    ExitCode::from(exit_code_for_exec_error(&err))
}

fn parse_args<I>(args: I) -> Result<Action, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter();
    // Skip argv[0] (executable name)
    let _program = iter.next();

    let mut mode: Option<EnvMode> = None;
    let mut options_ended = false;
    let mut env_file: Option<PathBuf> = None;

    for arg in iter.by_ref() {
        if !options_ended {
            if let Some(s) = arg.to_str() {
                if s == "--" {
                    options_ended = true;
                    continue;
                }
                if s.starts_with('-') && s != "-" {
                    match s {
                        "-h" | "--help" => return Ok(Action::Help),
                        "-V" | "--version" => return Ok(Action::Version),
                        "-n" | "--no-override" => set_mode(&mut mode, EnvMode::NoOverride)?,
                        "-i" | "--ignore-environment" => set_mode(&mut mode, EnvMode::KeepCore)?,
                        "-I" | "--ignore-all-environment" => {
                            set_mode(&mut mode, EnvMode::ClearAll)?
                        }
                        _ => return Err(CliError::UnknownOption(s.to_owned())),
                    }
                    continue;
                }
            } else if arg.as_encoded_bytes().starts_with(b"-") && arg.len() > 1 {
                return Err(CliError::UnknownOption(
                    arg.to_string_lossy().into_owned(),
                ));
            }
        }

        env_file = Some(PathBuf::from(arg));
        break;
    }

    let Some(env_file) = env_file else {
        return Err(CliError::MissingEnvFile);
    };

    let Some(command) = iter.next() else {
        return Err(CliError::MissingCommand);
    };

    let remaining_args: Vec<OsString> = iter.collect();

    Ok(Action::Run(Config {
        mode: mode.unwrap_or(EnvMode::Override),
        env_file,
        command,
        args: remaining_args,
    }))
}

fn set_mode(current: &mut Option<EnvMode>, next: EnvMode) -> Result<(), CliError> {
    if let Some(existing) = *current
        && existing != next
    {
        return Err(CliError::ConflictingModes(existing, next));
    }
    *current = Some(next);
    Ok(())
}

fn load_env_file(path: &Path) -> Result<Vec<(String, String)>, String> {
    let display_path = path.display();

    let file = File::open(path)
        .map_err(|e| format!("could not open env file '{display_path}': {e}"))?;

    if let Ok(meta) = file.metadata() {
        if meta.is_dir() {
            return Err(format!("env file '{display_path}' is a directory"));
        }
        if meta.is_file() && meta.len() > MAX_ENV_FILE_SIZE as u64 {
            return Err(format!(
                "env file '{display_path}' exceeds maximum size of {} MiB",
                MAX_ENV_FILE_SIZE / (1024 * 1024)
            ));
        }
    }

    let mut bytes = Vec::new();
    file.take((MAX_ENV_FILE_SIZE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("could not read env file '{display_path}': {e}"))?;

    if bytes.len() > MAX_ENV_FILE_SIZE {
        return Err(format!(
            "env file '{display_path}' exceeds maximum size of {} MiB",
            MAX_ENV_FILE_SIZE / (1024 * 1024)
        ));
    }

    if bytes.contains(&0) {
        return Err(format!(
            "env file '{display_path}' appears to be a binary file (did you forget to specify <ENV_FILE> before <COMMAND>?)"
        ));
    }

    let contents = String::from_utf8(bytes).map_err(|e| {
        format!(
            "env file '{display_path}' is not valid UTF-8 (byte offset {}): {e}",
            e.utf8_error().valid_up_to()
        )
    })?;

    parse_env_str(&contents, &display_path.to_string())
}

fn parse_env_str(contents: &str, source_name: &str) -> Result<Vec<(String, String)>, String> {
    let contents = contents.strip_prefix('\u{FEFF}').unwrap_or(contents);
    let mut envs = Vec::new();

    for item in dotenvy::from_read_iter(contents.as_bytes()) {
        let (key, value) =
            item.map_err(|e| format_dotenv_error(source_name, contents, e))?;

        validate_env_pair(&key, &value, source_name)?;
        envs.push((key, value));
    }

    Ok(envs)
}

fn format_dotenv_error(source_name: &str, contents: &str, err: dotenvy::Error) -> String {
    match err {
        dotenvy::Error::LineParse(fragment, idx) => {
            if let Some(line_num) = find_fragment_line(contents, &fragment) {
                format!(
                    "failed to parse '{source_name}' at line {line_num}: syntax error near byte {idx} in {fragment:?}"
                )
            } else {
                format!(
                    "failed to parse '{source_name}': syntax error near byte {idx} in {fragment:?}"
                )
            }
        }
        other => format!("failed to parse '{source_name}': {other}"),
    }
}

fn find_fragment_line(contents: &str, fragment: &str) -> Option<usize> {
    let target = fragment.lines().next().unwrap_or(fragment).trim_end();
    if target.is_empty() {
        return None;
    }
    for (i, line) in contents.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed == target || trimmed.ends_with(target) {
            return Some(i + 1);
        }
    }
    None
}

fn validate_env_pair(key: &str, value: &str, source_name: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err(format!("invalid empty variable name in '{source_name}'"));
    }
    if key.contains('=') || key.contains('\0') || key.chars().any(char::is_whitespace) {
        return Err(format!(
            "invalid variable name {key:?} in '{source_name}'"
        ));
    }
    if value.contains('\0') {
        return Err(format!(
            "value for variable {key:?} in '{source_name}' contains a NUL byte"
        ));
    }
    Ok(())
}

fn build_command(config: &Config, envs: Vec<(String, String)>) -> Command {
    let mut cmd = Command::new(&config.command);
    cmd.args(&config.args);

    match config.mode {
        EnvMode::Override => {
            cmd.envs(envs);
        }
        EnvMode::NoOverride => {
            for (k, v) in envs {
                if env::var_os(&k).is_none() {
                    cmd.env(k, v);
                }
            }
        }
        EnvMode::KeepCore => {
            cmd.env_clear();
            for &core_key in CORE_ENV_VARS {
                if let Some(val) = env::var_os(core_key) {
                    cmd.env(core_key, val);
                }
            }
            cmd.envs(envs);
        }
        EnvMode::ClearAll => {
            cmd.env_clear();
            cmd.envs(envs);
        }
    }

    cmd
}

fn exit_code_for_exec_error(err: &io::Error) -> u8 {
    match err.kind() {
        io::ErrorKind::NotFound => EXIT_NOT_FOUND,
        _ => EXIT_CANNOT_EXEC,
    }
}

fn print_help() {
    println!(
        "\
withenv {}
Load environment variables from an .env file and execute a command.

USAGE:
    withenv [OPTIONS] <ENV_FILE> <COMMAND> [ARGS...]

ARGS:
    <ENV_FILE>    Path to the .env file to load
    <COMMAND>     Program to execute
    [ARGS...]     Arguments passed directly to <COMMAND>

OPTIONS:
    -n, --no-override             Do not override existing environment variables
    -i, --ignore-environment      Clear environment except core variables
                                  (PATH, HOME, USER, LOGNAME, SHELL, TERM, TMPDIR, LANG, LC_ALL)
    -I, --ignore-all-environment  Start with a completely empty environment
    -h, --help                    Print help information
    -V, --version                 Print version information
    --                            Stop parsing options

EXAMPLES:
    withenv .env ./my-app --port 8080
    withenv -i .env.prod ./my-app
    withenv .env.base withenv .env.local ./my-app",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(slice: &[&str]) -> Vec<OsString> {
        slice.iter().map(OsString::from).collect()
    }

    #[test]
    fn test_parse_args_basic() {
        let res = parse_args(args(&["withenv", ".env", "my-cmd", "--flag", "-n"])).unwrap();
        assert_eq!(
            res,
            Action::Run(Config {
                mode: EnvMode::Override,
                env_file: PathBuf::from(".env"),
                command: OsString::from("my-cmd"),
                args: args(&["--flag", "-n"]),
            })
        );
    }

    #[test]
    fn test_parse_args_modes() {
        let res = parse_args(args(&["withenv", "-n", ".env", "cmd"])).unwrap();
        assert!(matches!(
            res,
            Action::Run(Config {
                mode: EnvMode::NoOverride,
                ..
            })
        ));

        let res = parse_args(args(&["withenv", "-i", ".env", "cmd"])).unwrap();
        assert!(matches!(
            res,
            Action::Run(Config {
                mode: EnvMode::KeepCore,
                ..
            })
        ));

        let res = parse_args(args(&["withenv", "-I", ".env", "cmd"])).unwrap();
        assert!(matches!(
            res,
            Action::Run(Config {
                mode: EnvMode::ClearAll,
                ..
            })
        ));
    }

    #[test]
    fn test_parse_args_help_and_version_only_before_env_file() {
        assert_eq!(
            parse_args(args(&["withenv", "-h"])).unwrap(),
            Action::Help
        );
        assert_eq!(
            parse_args(args(&["withenv", "--help"])).unwrap(),
            Action::Help
        );
        assert_eq!(
            parse_args(args(&["withenv", "-V"])).unwrap(),
            Action::Version
        );
        assert_eq!(
            parse_args(args(&["withenv", "--version"])).unwrap(),
            Action::Version
        );

        // Passing --help or -V AFTER <ENV_FILE> must be forwarded to the target command, not intercepted
        let res = parse_args(args(&["withenv", ".env", "cargo", "--help", "-V"])).unwrap();
        assert_eq!(
            res,
            Action::Run(Config {
                mode: EnvMode::Override,
                env_file: PathBuf::from(".env"),
                command: OsString::from("cargo"),
                args: args(&["--help", "-V"]),
            })
        );
    }

    #[test]
    fn test_parse_args_double_dash_allows_hyphen_env_file() {
        let res = parse_args(args(&["withenv", "-i", "--", "-weird.env", "cmd"])).unwrap();
        assert_eq!(
            res,
            Action::Run(Config {
                mode: EnvMode::KeepCore,
                env_file: PathBuf::from("-weird.env"),
                command: OsString::from("cmd"),
                args: vec![],
            })
        );
    }

    #[test]
    fn test_parse_args_errors() {
        assert_eq!(
            parse_args(args(&["withenv"])),
            Err(CliError::MissingEnvFile)
        );
        assert_eq!(
            parse_args(args(&["withenv", "-i"])),
            Err(CliError::MissingEnvFile)
        );
        assert_eq!(
            parse_args(args(&["withenv", ".env"])),
            Err(CliError::MissingCommand)
        );
        assert_eq!(
            parse_args(args(&["withenv", "--unknown", ".env", "cmd"])),
            Err(CliError::UnknownOption("--unknown".to_string()))
        );
        assert_eq!(
            parse_args(args(&["withenv", "-n", "-i", ".env", "cmd"])),
            Err(CliError::ConflictingModes(
                EnvMode::NoOverride,
                EnvMode::KeepCore
            ))
        );
        assert_eq!(
            parse_args(args(&["withenv", "-i", "-I", ".env", "cmd"])),
            Err(CliError::ConflictingModes(
                EnvMode::KeepCore,
                EnvMode::ClearAll
            ))
        );
    }

    #[test]
    fn test_parse_env_str_features() {
        let input = "\u{FEFF}\
# Comment with = sign: FOO=should_be_ignored
  # Indented comment = ignored

SIMPLE=123
QUOTED=\"hello world\"
SINGLE='raw $STRING # not a comment'
INLINE=value # inline comment
export EXPORTED=\"yes\"
MULTILINE=\"line1\\nline2\"
";
        let parsed = parse_env_str(input, "test.env").unwrap();
        assert_eq!(
            parsed,
            vec![
                ("SIMPLE".to_string(), "123".to_string()),
                ("QUOTED".to_string(), "hello world".to_string()),
                ("SINGLE".to_string(), "raw $STRING # not a comment".to_string()),
                ("INLINE".to_string(), "value".to_string()),
                ("EXPORTED".to_string(), "yes".to_string()),
                ("MULTILINE".to_string(), "line1\nline2".to_string()),
            ]
        );
    }

    #[test]
    fn test_parse_env_str_reports_line_number_on_error() {
        let input = "GOOD=1\nBAD=unquoted spaces here\n";
        let err = parse_env_str(input, ".env").unwrap_err();
        assert!(err.contains("at line 2"), "unexpected error: {err}");
    }
}

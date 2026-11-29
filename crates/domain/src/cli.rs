//! Command-line parsing, usage text, and shell completion scripts.
//! Pure logic with no UI, filesystem, or PDFium dependencies.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use crate::export::Format;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Open(OpenOptions),
    Recent,
    Sessions { name: Option<String> },
    Export(ExportOptions),
    Search(SearchOptions),
    Outline { path: PathBuf },
    Completions(Shell),
    Help,
    Version,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenOptions {
    pub targets: Vec<OpenTarget>,
    /// Page number, page label, or law article (`art. 37`).
    pub page: Option<String>,
    /// Initial search query to highlight.
    pub search: Option<String>,
    /// Session to switch to (or create) before opening targets.
    pub session: Option<String>,
    /// Open an independent window instead of forwarding to a running instance.
    pub new_window: bool,
    /// Stay attached to the calling terminal instead of detaching (Unix).
    pub foreground: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    File { path: PathBuf, page: Option<String> },
    Stdin,
    Url(String),
    Law(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub path: PathBuf,
    pub format: Format,
    pub by_section: bool,
    /// Raw color filters (keys like `yellow` or user-configured color names).
    pub colors: Vec<String>,
    pub output: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    pub query: String,
    pub paths: Vec<PathBuf>,
    pub session: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

fn err(msg: impl Into<String>) -> CliError {
    CliError(msg.into())
}

/// Parses command-line arguments (excluding argv[0]).
pub fn parse<I, S>(args: I) -> Result<Command, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let Some(first) = args.first() else {
        return Ok(Command::Open(OpenOptions::default()));
    };

    if let Some(word) = first.to_str() {
        match word {
            "-h" | "--help" | "help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "recent" => return parse_recent(&args[1..]),
            "sessions" => return parse_sessions(&args[1..]),
            "export" => return parse_export(&args[1..]),
            "search" => return parse_search(&args[1..]),
            "outline" => return parse_outline(&args[1..]),
            "completions" => return parse_completions(&args[1..]),
            _ => {}
        }
    }

    parse_open(&args)
}

fn parse_open(args: &[OsString]) -> Result<Command, CliError> {
    let mut opts = OpenOptions::default();
    let mut i = 0;
    let mut literal = false;

    while i < args.len() {
        let arg = &args[i];
        i += 1;

        if literal {
            opts.targets.push(file_target(arg, false));
            continue;
        }

        if let Some(s) = arg.to_str() {
            match s {
                "--" => {
                    literal = true;
                    continue;
                }
                "-h" | "--help" => return Ok(Command::Help),
                "-V" | "--version" => return Ok(Command::Version),
                "-w" | "--new-window" => {
                    opts.new_window = true;
                    continue;
                }
                "-f" | "--foreground" => {
                    opts.foreground = true;
                    continue;
                }
                "-p" | "--page" => {
                    opts.page = Some(next_str(args, &mut i, s)?);
                    continue;
                }
                "-q" | "--search" | "--find" => {
                    opts.search = Some(next_str(args, &mut i, s)?);
                    continue;
                }
                "-s" | "--session" => {
                    opts.session = Some(next_str(args, &mut i, s)?);
                    continue;
                }
                "-l" | "--law" => {
                    opts.targets
                        .push(OpenTarget::Law(next_str(args, &mut i, s)?));
                    continue;
                }
                "-" => {
                    opts.targets.push(OpenTarget::Stdin);
                    continue;
                }
                _ => {
                    if let Some(val) = s.strip_prefix("--page=") {
                        opts.page = Some(non_empty("--page", val)?);
                        continue;
                    }
                    if let Some(val) = s
                        .strip_prefix("--search=")
                        .or_else(|| s.strip_prefix("--find="))
                    {
                        opts.search = Some(non_empty("--search", val)?);
                        continue;
                    }
                    if let Some(val) = s.strip_prefix("--session=") {
                        opts.session = Some(non_empty("--session", val)?);
                        continue;
                    }
                    if let Some(val) = s.strip_prefix("--law=") {
                        opts.targets.push(OpenTarget::Law(non_empty("--law", val)?));
                        continue;
                    }
                    if s.starts_with('-') {
                        return Err(err(format!("unknown option '{s}' (try `leme --help`)")));
                    }
                    if is_http_url(s) {
                        opts.targets.push(OpenTarget::Url(s.to_owned()));
                        continue;
                    }
                }
            }
        }

        opts.targets.push(file_target(arg, true));
    }

    Ok(Command::Open(opts))
}

fn parse_recent(args: &[OsString]) -> Result<Command, CliError> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }
    if let Some(extra) = args.first() {
        return Err(err(format!(
            "`recent` takes no arguments (unexpected '{}')",
            extra.to_string_lossy()
        )));
    }
    Ok(Command::Recent)
}

fn parse_sessions(args: &[OsString]) -> Result<Command, CliError> {
    let mut name = None;
    for arg in args {
        if let Some(s) = arg.to_str() {
            if s == "-h" || s == "--help" {
                return Ok(Command::Help);
            }
            if s.starts_with('-') {
                return Err(err(format!("unknown option '{s}' for `sessions`")));
            }
        }
        if name.is_some() {
            return Err(err("`sessions` accepts at most one session name"));
        }
        name = Some(arg.to_string_lossy().into_owned());
    }
    Ok(Command::Sessions { name })
}

fn parse_export(args: &[OsString]) -> Result<Command, CliError> {
    let mut path: Option<PathBuf> = None;
    let mut format = Format::Markdown;
    let mut by_section: Option<bool> = None;
    let mut format_default_section = true;
    let mut colors = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    let mut literal = false;

    while i < args.len() {
        let arg = &args[i];
        i += 1;

        if !literal {
            if let Some(s) = arg.to_str() {
                match s {
                    "--" => {
                        literal = true;
                        continue;
                    }
                    "-h" | "--help" => return Ok(Command::Help),
                    "-f" | "--format" => {
                        let val = next_str(args, &mut i, s)?;
                        let (fmt, default_sec) = parse_export_format(&val)?;
                        format = fmt;
                        format_default_section = default_sec;
                        continue;
                    }
                    "--by-section" => {
                        by_section = Some(true);
                        continue;
                    }
                    "--by-page" => {
                        by_section = Some(false);
                        continue;
                    }
                    "-c" | "--color" => {
                        let val = next_str(args, &mut i, s)?;
                        push_colors(&mut colors, &val);
                        continue;
                    }
                    "-o" | "--output" => {
                        output = Some(next_path(args, &mut i, s)?);
                        continue;
                    }
                    _ => {
                        if let Some(val) = s.strip_prefix("--format=") {
                            let (fmt, default_sec) = parse_export_format(val)?;
                            format = fmt;
                            format_default_section = default_sec;
                            continue;
                        }
                        if let Some(val) = s.strip_prefix("--color=") {
                            push_colors(&mut colors, val);
                            continue;
                        }
                        if let Some(val) = s.strip_prefix("--output=") {
                            if val.is_empty() {
                                return Err(err("--output requires a path"));
                            }
                            output = Some(PathBuf::from(val));
                            continue;
                        }
                        if s.starts_with('-') {
                            return Err(err(format!("unknown option '{s}' for `export`")));
                        }
                    }
                }
            }
        }

        if path.is_some() {
            return Err(err("`export` expects a single document path"));
        }
        path = Some(PathBuf::from(arg));
    }

    let path = path.ok_or_else(|| err("`export` requires a document path"))?;
    Ok(Command::Export(ExportOptions {
        path,
        format,
        by_section: by_section.unwrap_or(format_default_section),
        colors,
        output,
    }))
}

fn parse_export_format(s: &str) -> Result<(Format, bool), CliError> {
    match s.to_ascii_lowercase().as_str() {
        "md" | "markdown" => Ok((Format::Markdown, true)),
        "obsidian" => Ok((Format::Markdown, false)),
        "anki" | "tsv" => Ok((Format::Anki, false)),
        "csv" => Ok((Format::Csv, false)),
        _ => Err(err(format!(
            "unknown format '{s}' (expected: md, obsidian, anki, csv)"
        ))),
    }
}

fn push_colors(out: &mut Vec<String>, raw: &str) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
}

fn parse_search(args: &[OsString]) -> Result<Command, CliError> {
    let mut query: Option<String> = None;
    let mut paths = Vec::new();
    let mut session = None;
    let mut i = 0;
    let mut literal = false;

    while i < args.len() {
        let arg = &args[i];
        i += 1;

        if !literal {
            if let Some(s) = arg.to_str() {
                match s {
                    "--" => {
                        literal = true;
                        continue;
                    }
                    "-h" | "--help" => return Ok(Command::Help),
                    "-s" | "--session" => {
                        session = Some(next_str(args, &mut i, s)?);
                        continue;
                    }
                    _ => {
                        if let Some(val) = s.strip_prefix("--session=") {
                            session = Some(non_empty("--session", val)?);
                            continue;
                        }
                        if s.starts_with('-') {
                            return Err(err(format!("unknown option '{s}' for `search`")));
                        }
                    }
                }
            }
        }

        if query.is_none() {
            query = Some(arg.to_string_lossy().into_owned());
        } else {
            paths.push(PathBuf::from(arg));
        }
    }

    let query = query
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| err("`search` requires a query"))?;
    Ok(Command::Search(SearchOptions {
        query,
        paths,
        session,
    }))
}

fn parse_outline(args: &[OsString]) -> Result<Command, CliError> {
    let mut path: Option<PathBuf> = None;
    let mut literal = false;
    for arg in args {
        if !literal {
            if let Some(s) = arg.to_str() {
                if s == "--" {
                    literal = true;
                    continue;
                }
                if s == "-h" || s == "--help" {
                    return Ok(Command::Help);
                }
                if s.starts_with('-') {
                    return Err(err(format!("unknown option '{s}' for `outline`")));
                }
            }
        }
        if path.is_some() {
            return Err(err("`outline` expects a single document path"));
        }
        path = Some(PathBuf::from(arg));
    }
    let path = path.ok_or_else(|| err("`outline` requires a document path"))?;
    Ok(Command::Outline { path })
}

fn parse_completions(args: &[OsString]) -> Result<Command, CliError> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Command::Help);
    }
    let Some(arg) = args.first() else {
        return Err(err("`completions` requires a shell (bash, zsh, fish)"));
    };
    if args.len() > 1 {
        return Err(err("`completions` expects a single shell name"));
    }
    let shell_name = arg.to_string_lossy();
    let shell = Shell::parse(&shell_name).ok_or_else(|| {
        err(format!(
            "unknown shell '{shell_name}' (expected: bash, zsh, fish)"
        ))
    })?;
    Ok(Command::Completions(shell))
}

fn next_str(args: &[OsString], i: &mut usize, flag: &str) -> Result<String, CliError> {
    let val = args
        .get(*i)
        .ok_or_else(|| err(format!("{flag} requires a value")))?;
    *i += 1;
    let s = val
        .to_str()
        .ok_or_else(|| err(format!("{flag} value must be valid UTF-8")))?;
    non_empty(flag, s)
}

fn next_path(args: &[OsString], i: &mut usize, flag: &str) -> Result<PathBuf, CliError> {
    let val = args
        .get(*i)
        .ok_or_else(|| err(format!("{flag} requires a path")))?;
    *i += 1;
    if val.is_empty() {
        return Err(err(format!("{flag} requires a path")));
    }
    Ok(PathBuf::from(val))
}

fn non_empty(flag: &str, val: &str) -> Result<String, CliError> {
    if val.is_empty() {
        Err(err(format!("{flag} requires a value")))
    } else {
        Ok(val.to_owned())
    }
}

fn is_http_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// Splits `book.pdf:42` or `book.pdf:iv` into `(book.pdf, Some("42"))`, while
/// leaving Windows drive letters (`C:\book.pdf`) untouched.
fn file_target(arg: &OsStr, allow_page_suffix: bool) -> OpenTarget {
    if allow_page_suffix {
        if let Some(s) = arg.to_str() {
            if let Some((left, right)) = s.rsplit_once(':') {
                if !right.is_empty()
                    && !right.contains(['/', '\\'])
                    && left.len() > 4
                    && left[left.len() - 4..].eq_ignore_ascii_case(".pdf")
                {
                    return OpenTarget::File {
                        path: PathBuf::from(left),
                        page: Some(right.to_owned()),
                    };
                }
            }
        }
    }
    OpenTarget::File {
        path: PathBuf::from(arg),
        page: None,
    }
}

pub fn usage() -> &'static str {
    "\
Leme — fast, minimal, local-first PDF reader

USAGE:
    leme [OPTIONS] [FILE[:PAGE] | URL | -]...
    leme <SUBCOMMAND> [ARGS...]

OPTIONS:
    -p, --page <SPEC>       Open at page number, label (iv), or law article (art. 37)
    -q, --search <QUERY>    Search and highlight QUERY after opening
    -s, --session <NAME>    Switch to (or create) session NAME
    -l, --law <QUERY>       Open a Brazilian law shortcut (e.g. \"cf 37\", \"cpc 1015\")
    -w, --new-window        Open a separate window instead of reusing a running one
    -f, --foreground        Stay attached to the terminal instead of detaching (Unix)
    -h, --help              Show this help
    -V, --version           Show version

    Pass `-` to read a PDF from standard input (e.g. `man -Tpdf ls | leme -`).
    Use `--` before filenames starting with `-`.

SUBCOMMANDS:
    recent                  List recent document paths (one per line)
    sessions [NAME]         List sessions, or the tabs in session NAME
    export <FILE> [OPTS]    Export annotations to stdout (or -o FILE)
                              -f, --format <md|obsidian|anki|csv>  (default: md)
                              --by-section | --by-page
                              -c, --color <NAME>  (repeatable or comma-separated)
                              -o, --output <FILE>
    search <QUERY> [FILES]  Search text across FILES (or current/[-s] session)
    outline <FILE>          Print the document's outline with page numbers
    completions <SHELL>     Print shell completion script (bash, zsh, fish)"
}

pub fn completion_script(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash => BASH_COMPLETION,
        Shell::Zsh => ZSH_COMPLETION,
        Shell::Fish => FISH_COMPLETION,
    }
}

const BASH_COMPLETION: &str = r#"_leme() {
    local cur prev words cword
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"

    local subcommands="recent sessions export search outline completions help"
    local open_opts="-p --page -q --search --find -s --session -l --law -w --new-window -f --foreground -h --help -V --version"

    if [[ ${COMP_CWORD} -eq 1 ]]; then
        if [[ "$cur" == -* ]]; then
            COMPREPLY=( $(compgen -W "$open_opts" -- "$cur") )
            return
        fi
        COMPREPLY=( $(compgen -W "$subcommands" -- "$cur") )
        COMPREPLY+=( $(compgen -f -X '!*.[pP][dD][fF]' -- "$cur") )
        COMPREPLY+=( $(compgen -d -- "$cur") )
        return
    fi

    case "$prev" in
        -s|--session)
            local sessions
            sessions=$(leme sessions 2>/dev/null)
            local IFS=$'\n'
            COMPREPLY=( $(compgen -W "$sessions" -- "$cur") )
            return
            ;;
        -f|--format)
            if [[ "${COMP_WORDS[1]}" == "export" ]]; then
                COMPREPLY=( $(compgen -W "md markdown obsidian anki csv" -- "$cur") )
                return
            fi
            ;;
        -c|--color)
            COMPREPLY=( $(compgen -W "yellow red green blue pink" -- "$cur") )
            return
            ;;
        -o|--output)
            COMPREPLY=( $(compgen -f -- "$cur") )
            return
            ;;
    esac

    case "${COMP_WORDS[1]}" in
        sessions)
            local sessions
            sessions=$(leme sessions 2>/dev/null)
            local IFS=$'\n'
            COMPREPLY=( $(compgen -W "$sessions" -- "$cur") )
            ;;
        export)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "-f --format --by-section --by-page -c --color -o --output -h --help" -- "$cur") )
            else
                COMPREPLY=( $(compgen -f -X '!*.[pP][dD][fF]' -- "$cur") $(compgen -d -- "$cur") )
            fi
            ;;
        search)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "-s --session -h --help" -- "$cur") )
            else
                COMPREPLY=( $(compgen -f -X '!*.[pP][dD][fF]' -- "$cur") $(compgen -d -- "$cur") )
            fi
            ;;
        outline)
            COMPREPLY=( $(compgen -f -X '!*.[pP][dD][fF]' -- "$cur") $(compgen -d -- "$cur") )
            ;;
        completions)
            COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") )
            ;;
        *)
            if [[ "$cur" == -* ]]; then
                COMPREPLY=( $(compgen -W "$open_opts" -- "$cur") )
            else
                COMPREPLY=( $(compgen -f -X '!*.[pP][dD][fF]' -- "$cur") $(compgen -d -- "$cur") )
            fi
            ;;
    esac
}
complete -o filenames -F _leme leme
"#;

const ZSH_COMPLETION: &str = r#"#compdef leme

_leme_sessions() {
    local -a sessions
    sessions=(${(f)"$(leme sessions 2>/dev/null)"})
    _describe 'session' sessions
}

_leme() {
    local -a subcommands
    subcommands=(
        'recent:List recent document paths'
        'sessions:List sessions or tabs in a session'
        'export:Export annotations to stdout or file'
        'search:Search text across PDFs or a session'
        'outline:Print a PDF outline with page numbers'
        'completions:Print shell completion script'
        'help:Show help'
    )

    if (( CURRENT == 2 )); then
        _alternative \
            'subcommands:subcommand:_describe -t subcommands subcommand subcommands' \
            'options:option:_arguments -s \
                {-p,--page}"[Open at page, label, or article]:spec:" \
                {-q,--search,--find}"[Search and highlight query]:query:" \
                {-s,--session}"[Switch to or create session]:session:_leme_sessions" \
                {-l,--law}"[Open Brazilian law shortcut]:query:" \
                {-w,--new-window}"[Open a new window]" \
                {-f,--foreground}"[Stay attached to terminal]" \
                {-h,--help}"[Show help]" \
                {-V,--version}"[Show version]"' \
            'files:PDF file:_files -g "*.pdf(-.)"'
        return
    fi

    case "$words[2]" in
        sessions)
            _arguments '1:session:_leme_sessions'
            ;;
        export)
            _arguments -s \
                '(-f --format)'{-f,--format}'[Output format]:format:(md markdown obsidian anki csv)' \
                '--by-section[Group Markdown by outline section]' \
                '--by-page[Group Markdown by page]' \
                '*'{-c,--color}'[Filter by highlight color]:color:(yellow red green blue pink)' \
                '(-o --output)'{-o,--output}'[Write to file]:file:_files' \
                '1:PDF file:_files -g "*.pdf(-.)"'
            ;;
        search)
            _arguments -s \
                '(-s --session)'{-s,--session}'[Search tabs in session]:session:_leme_sessions' \
                '1:query:' \
                '*:PDF file:_files -g "*.pdf(-.)"'
            ;;
        outline)
            _arguments '1:PDF file:_files -g "*.pdf(-.)"'
            ;;
        completions)
            _arguments '1:shell:(bash zsh fish)'
            ;;
        recent|help)
            ;;
        *)
            _arguments -s \
                '(-p --page)'{-p,--page}'[Open at page, label, or article]:spec:' \
                '(-q --search --find)'{-q,--search,--find}'[Search and highlight query]:query:' \
                '(-s --session)'{-s,--session}'[Switch to or create session]:session:_leme_sessions' \
                '*'{-l,--law}'[Open Brazilian law shortcut]:query:' \
                '(-w --new-window)'{-w,--new-window}'[Open a new window]' \
                '(-f --foreground)'{-f,--foreground}'[Stay attached to terminal]' \
                '(-h --help)'{-h,--help}'[Show help]' \
                '(-V --version)'{-V,--version}'[Show version]' \
                '*:PDF file:_files -g "*.pdf(-.)"'
            ;;
    esac
}

_leme "$@"
"#;

const FISH_COMPLETION: &str = r#"function __leme_no_subcommand
    for cmd in recent sessions export search outline completions help
        if __fish_seen_subcommand_from $cmd
            return 1
        end
    end
    return 0
end

complete -c leme -n __leme_no_subcommand -a recent -d 'List recent document paths'
complete -c leme -n __leme_no_subcommand -a sessions -d 'List sessions or tabs in a session'
complete -c leme -n __leme_no_subcommand -a export -d 'Export annotations to stdout or file'
complete -c leme -n __leme_no_subcommand -a search -d 'Search text across PDFs or a session'
complete -c leme -n __leme_no_subcommand -a outline -d 'Print a PDF outline with page numbers'
complete -c leme -n __leme_no_subcommand -a completions -d 'Print shell completion script'

complete -c leme -n __leme_no_subcommand -s p -l page -r -d 'Open at page, label, or article'
complete -c leme -n __leme_no_subcommand -s q -l search -r -d 'Search and highlight query'
complete -c leme -n __leme_no_subcommand -s s -l session -xa '(leme sessions 2>/dev/null)' -d 'Switch to or create session'
complete -c leme -n __leme_no_subcommand -s l -l law -r -d 'Open Brazilian law shortcut'
complete -c leme -n __leme_no_subcommand -s w -l new-window -d 'Open a new window'
complete -c leme -n __leme_no_subcommand -s f -l foreground -d 'Stay attached to terminal'
complete -c leme -s h -l help -d 'Show help'
complete -c leme -n __leme_no_subcommand -s V -l version -d 'Show version'

complete -c leme -n '__fish_seen_subcommand_from sessions' -xa '(leme sessions 2>/dev/null)'
complete -c leme -n '__fish_seen_subcommand_from export' -s f -l format -xa 'md markdown obsidian anki csv' -d 'Output format'
complete -c leme -n '__fish_seen_subcommand_from export' -l by-section -d 'Group Markdown by outline section'
complete -c leme -n '__fish_seen_subcommand_from export' -l by-page -d 'Group Markdown by page'
complete -c leme -n '__fish_seen_subcommand_from export' -s c -l color -xa 'yellow red green blue pink' -d 'Filter by highlight color'
complete -c leme -n '__fish_seen_subcommand_from export' -s o -l output -r -F -d 'Write to file'
complete -c leme -n '__fish_seen_subcommand_from search' -s s -l session -xa '(leme sessions 2>/dev/null)' -d 'Search tabs in session'
complete -c leme -n '__fish_seen_subcommand_from completions' -xa 'bash zsh fish'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_flags_targets_and_page_suffix() {
        let cmd = parse([
            "-s",
            "tese",
            "-p",
            "art. 37",
            "-q",
            "licitação",
            "-w",
            "-f",
            "-l",
            "cf 5",
            "book.pdf:42",
            "https://example.com/law.htm",
            "-",
            "--",
            "-odd.pdf:9",
        ])
        .unwrap();

        assert_eq!(
            cmd,
            Command::Open(OpenOptions {
                targets: vec![
                    OpenTarget::Law("cf 5".into()),
                    OpenTarget::File {
                        path: PathBuf::from("book.pdf"),
                        page: Some("42".into()),
                    },
                    OpenTarget::Url("https://example.com/law.htm".into()),
                    OpenTarget::Stdin,
                    OpenTarget::File {
                        path: PathBuf::from("-odd.pdf:9"),
                        page: None,
                    },
                ],
                page: Some("art. 37".into()),
                search: Some("licitação".into()),
                session: Some("tese".into()),
                new_window: true,
                foreground: true,
            })
        );
    }

    #[test]
    fn windows_drive_letter_not_split_as_page() {
        let cmd = parse([r"C:\docs\manual.pdf", r"C:\docs\manual.pdf:iv"]).unwrap();
        assert_eq!(
            cmd,
            Command::Open(OpenOptions {
                targets: vec![
                    OpenTarget::File {
                        path: PathBuf::from(r"C:\docs\manual.pdf"),
                        page: None,
                    },
                    OpenTarget::File {
                        path: PathBuf::from(r"C:\docs\manual.pdf"),
                        page: Some("iv".into()),
                    },
                ],
                ..Default::default()
            })
        );
    }

    #[test]
    fn subcommands_parse_options() {
        assert_eq!(parse(["recent"]).unwrap(), Command::Recent);
        assert_eq!(
            parse(["sessions", "study"]).unwrap(),
            Command::Sessions {
                name: Some("study".into()),
            }
        );
        assert_eq!(
            parse([
                "export",
                "notes.pdf",
                "-f",
                "obsidian",
                "-c",
                "yellow,red",
                "-o",
                "out.md",
            ])
            .unwrap(),
            Command::Export(ExportOptions {
                path: PathBuf::from("notes.pdf"),
                format: Format::Markdown,
                by_section: false,
                colors: vec!["yellow".into(), "red".into()],
                output: Some(PathBuf::from("out.md")),
            })
        );
        assert_eq!(
            parse(["search", "-s", "work", "rust", "a.pdf"]).unwrap(),
            Command::Search(SearchOptions {
                query: "rust".into(),
                paths: vec![PathBuf::from("a.pdf")],
                session: Some("work".into()),
            })
        );
        assert_eq!(
            parse(["outline", "a.pdf"]).unwrap(),
            Command::Outline {
                path: PathBuf::from("a.pdf"),
            }
        );
        assert_eq!(
            parse(["completions", "zsh"]).unwrap(),
            Command::Completions(Shell::Zsh)
        );
    }

    #[test]
    fn rejects_bad_flags_and_missing_values() {
        assert!(parse(["--bogus"]).is_err());
        assert!(parse(["-p"]).is_err());
        assert!(parse(["export"]).is_err());
        assert!(parse(["export", "a.pdf", "-f", "xml"]).is_err());
        assert!(parse(["search"]).is_err());
        assert!(parse(["completions", "tcsh"]).is_err());
    }
}

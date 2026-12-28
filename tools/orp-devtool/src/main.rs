//! Dev-only JSON wrapper around the engine, used by the differential
//! harness in tests/differential. Never published; see Cargo.toml.

use std::process::ExitCode;

use std::cell::RefCell;

use open_redact_pdf::{
    DocumentSignatures, PdfCredential, PdfDocument, PdfError, RedactionPlan, ResourceLimits, limits,
};
use serde::Serialize;

/// Error carried out of every fallible path in this tool.
///
/// `kind` is a bounded, machine-facing token assigned at the error site, so a
/// harness can group failures without parsing prose. It never embeds a path or
/// any other per-run value; `message` is the human-facing text and may.
#[derive(Debug)]
struct CliError {
    kind: &'static str,
    message: String,
}

impl CliError {
    /// Argument parsing failure.
    fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: "usage",
            message: message.into(),
        }
    }

    /// Filesystem read or write failure.
    fn io(message: impl Into<String>) -> Self {
        Self {
            kind: "io",
            message: message.into(),
        }
    }

    /// Redaction plan deserialization failure.
    fn plan_json(message: impl Into<String>) -> Self {
        Self {
            kind: "plan_json",
            message: message.into(),
        }
    }

    /// Any failure reported by the engine facade, plus the (practically
    /// unreachable) case of engine-produced values that cannot be serialized.
    fn engine(message: impl Into<String>) -> Self {
        Self {
            kind: "engine",
            message: message.into(),
        }
    }
}

#[derive(Debug)]
enum Command {
    Info {
        path: String,
    },
    Extract {
        page: Option<usize>,
        path: String,
    },
    Search {
        page: usize,
        query: String,
        path: String,
    },
    Apply {
        plan: String,
        out: String,
        path: String,
    },
}

#[derive(Debug, Default)]
struct Globals {
    pretty: bool,
    password: Option<String>,
    limits: ResourceLimits,
    /// Print to stderr how much of each limit was used.
    usage: bool,
    used: RefCell<Option<ResourceLimits>>,
}

impl Globals {
    /// One call of the engine under the limits, counted by itself.
    fn call<T>(&self, work: impl FnOnce() -> Result<T, PdfError>) -> Result<T, CliError> {
        let (result, used) = limits::measured(&self.limits, work);
        let mut most = self.used.borrow_mut();
        *most = Some(most.map_or(used, |most| most.max(used)));
        result.map_err(|error| CliError::engine(format!("{error}")))
    }
}

#[derive(Serialize)]
struct PageSummary {
    index: usize,
    width: f64,
    height: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InfoOutput {
    page_count: usize,
    pages: Vec<PageSummary>,
    /// What the document carries in the way of digital signatures. Always
    /// emitted, so a harness reading this can tell "no signatures" from
    /// "this build does not report them".
    signatures: DocumentSignatures,
}

#[derive(Serialize)]
struct ErrorBody {
    kind: &'static str,
    message: String,
}

#[derive(Serialize)]
struct ErrorOutput {
    error: ErrorBody,
}

/// Reads the value that follows a value-taking flag.
fn value_at(args: &[String], index: usize, name: &str) -> Result<String, CliError> {
    args.get(index)
        .cloned()
        .ok_or_else(|| CliError::usage(format!("{name} requires a value")))
}

/// Single pass over argv producing both the subcommand and the global flags.
///
/// Globals are resolved here rather than in a second scan so that flag values
/// can never be re-read as flags: in `--query --pretty`, `--pretty` is the
/// query and not a request to pretty-print.
fn parse_args(args: &[String]) -> Result<(Command, Globals), CliError> {
    let mut globals = Globals::default();
    let mut rest: Vec<&String> = Vec::new();
    let mut page: Option<String> = None;
    let mut query: Option<String> = None;
    let mut plan: Option<String> = None;
    let mut out: Option<String> = None;

    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--page" => {
                index += 1;
                page = Some(value_at(args, index, "--page")?);
            }
            "--query" => {
                index += 1;
                query = Some(value_at(args, index, "--query")?);
            }
            "--plan" => {
                index += 1;
                plan = Some(value_at(args, index, "--plan")?);
            }
            "--out" => {
                index += 1;
                out = Some(value_at(args, index, "--out")?);
            }
            "--password" => {
                index += 1;
                globals.password = Some(value_at(args, index, "--password")?);
            }
            "--limits" => {
                index += 1;
                globals.limits = serde_json::from_str(&value_at(args, index, "--limits")?)
                    .map_err(|error| CliError::usage(format!("--limits: {error}")))?;
            }
            "--usage" => globals.usage = true,
            "--pretty" => globals.pretty = true,
            other if other.starts_with("--") => {
                return Err(CliError::usage(format!("unknown flag {other}")));
            }
            _ => rest.push(&args[index]),
        }
        index += 1;
    }

    let subcommand = rest
        .first()
        .ok_or_else(|| CliError::usage("expected a subcommand"))?
        .as_str();
    let path = rest
        .get(1)
        .map(|value| value.to_string())
        .ok_or_else(|| CliError::usage("expected a pdf path"))?;
    if let Some(extra) = rest.get(2) {
        return Err(CliError::usage(format!(
            "unexpected extra argument {extra}"
        )));
    }

    let command = match subcommand {
        "info" => Command::Info { path },
        "extract" => {
            let page = match page.as_deref() {
                None | Some("all") => None,
                Some(value) => Some(value.parse::<usize>().map_err(|_| {
                    CliError::usage(format!("--page expects a number or all, got {value}"))
                })?),
            };
            Command::Extract { page, path }
        }
        "search" => Command::Search {
            page: page
                .ok_or_else(|| CliError::usage("search requires --page"))?
                .parse::<usize>()
                .map_err(|_| CliError::usage("--page expects a number"))?,
            query: query.ok_or_else(|| CliError::usage("search requires --query"))?,
            path,
        },
        "apply" => Command::Apply {
            plan: plan.ok_or_else(|| CliError::usage("apply requires --plan"))?,
            out: out.ok_or_else(|| CliError::usage("apply requires --out"))?,
            path,
        },
        other => return Err(CliError::usage(format!("unknown subcommand {other}"))),
    };

    Ok((command, globals))
}

fn open(path: &str, globals: &Globals) -> Result<PdfDocument, CliError> {
    let bytes = std::fs::read(path)
        .map_err(|error| CliError::io(format!("cannot read {path}: {error}")))?;
    let password = globals.password.as_deref().unwrap_or("").as_bytes();
    let credential = PdfCredential::Password(password);
    globals.call(|| PdfDocument::open_with_limits(&bytes, credential, globals.limits))
}

fn emit<T: Serialize>(value: &T, pretty: bool) -> Result<(), CliError> {
    let rendered = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| CliError::engine(format!("cannot serialize result: {error}")))?;
    println!("{rendered}");
    Ok(())
}

fn run(command: Command, globals: &Globals) -> Result<(), CliError> {
    match command {
        Command::Info { path } => {
            let document = open(&path, globals)?;
            let mut pages = Vec::new();
            for index in 0..document.page_count() {
                let size = document
                    .page_size(index)
                    .map_err(|e| CliError::engine(format!("{e}")))?;
                pages.push(PageSummary {
                    index,
                    width: size.width,
                    height: size.height,
                });
            }
            let signatures = globals.call(|| document.signatures())?;
            emit(
                &InfoOutput {
                    page_count: document.page_count(),
                    pages,
                    signatures,
                },
                globals.pretty,
            )
        }
        Command::Extract { page, path } => {
            let document = open(&path, globals)?;
            match page {
                Some(index) => {
                    let text = globals.call(|| document.extract_text(index))?;
                    emit(&text, globals.pretty)
                }
                None => {
                    let mut all = Vec::new();
                    for index in 0..document.page_count() {
                        all.push(globals.call(|| document.extract_text(index))?);
                    }
                    emit(&all, globals.pretty)
                }
            }
        }
        Command::Search { page, query, path } => {
            let document = open(&path, globals)?;
            let matches = globals.call(|| document.search_text(page, &query))?;
            emit(&matches, globals.pretty)
        }
        Command::Apply { plan, out, path } => {
            let mut document = open(&path, globals)?;
            let plan_bytes = std::fs::read(&plan)
                .map_err(|error| CliError::io(format!("cannot read {plan}: {error}")))?;
            let plan: RedactionPlan = serde_json::from_slice(&plan_bytes).map_err(|error| {
                CliError::plan_json(format!("cannot parse plan {plan}: {error}"))
            })?;
            let report = globals.call(|| document.apply_redactions(plan))?;
            let saved = globals.call(|| document.save())?;
            std::fs::write(&out, saved)
                .map_err(|error| CliError::io(format!("cannot write {out}: {error}")))?;
            emit(&report, globals.pretty)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = parse_args(&args).and_then(|(command, globals)| {
        let result = run(command, &globals);
        if let Some(used) = globals.used.borrow().filter(|_| globals.usage) {
            eprintln!("{}", serde_json::to_string(&used).unwrap_or_default());
        }
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError { kind, message }) => {
            let body = ErrorOutput {
                error: ErrorBody { kind, message },
            };
            println!(
                "{}",
                serde_json::to_string(&body).unwrap_or_else(|_| "{\"error\":{}}".to_string())
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Globals, parse_args, run};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_extract_with_page_number() {
        let (command, _globals) =
            parse_args(&args(&["extract", "--page", "2", "in.pdf"])).expect("extract should parse");
        match command {
            Command::Extract { page, path, .. } => {
                assert_eq!(page, Some(2));
                assert_eq!(path, "in.pdf");
            }
            other => panic!("expected Extract, got {other:?}"),
        }
    }

    #[test]
    fn parses_extract_all_pages() {
        let (command, _globals) = parse_args(&args(&["extract", "--page", "all", "in.pdf"]))
            .expect("extract all should parse");
        match command {
            Command::Extract { page, .. } => assert_eq!(page, None),
            other => panic!("expected Extract, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_subcommand() {
        let error =
            parse_args(&args(&["frobnicate", "in.pdf"])).expect_err("unknown subcommand must fail");
        assert!(
            error.message.contains("frobnicate"),
            "got: {}",
            error.message
        );
    }

    #[test]
    fn rejects_missing_path() {
        assert!(parse_args(&args(&["info"])).is_err());
    }

    #[test]
    fn usage_failure_reports_the_usage_kind() {
        let error =
            parse_args(&args(&["frobnicate", "in.pdf"])).expect_err("unknown subcommand must fail");
        assert_eq!(error.kind, "usage");
    }

    #[test]
    fn io_failure_reports_the_io_kind_without_leaking_the_path_into_kind() {
        let path = "/nonexistent-orp-devtool-fixture.pdf";
        let error = run(
            Command::Info {
                path: path.to_string(),
            },
            &Globals::default(),
        )
        .expect_err("a missing file must fail");
        assert_eq!(error.kind, "io");
        assert!(error.message.contains(path), "got: {}", error.message);
    }

    #[test]
    fn flag_shaped_query_value_is_not_read_as_a_global() {
        let (command, globals) = parse_args(&args(&[
            "search", "--page", "0", "--query", "--pretty", "doc.pdf",
        ]))
        .expect("a flag-shaped query value should parse");
        match command {
            Command::Search { query, path, .. } => {
                assert_eq!(query, "--pretty");
                assert_eq!(path, "doc.pdf");
            }
            other => panic!("expected Search, got {other:?}"),
        }
        assert!(
            !globals.pretty,
            "--pretty consumed as a query value must not enable pretty printing"
        );
    }

    #[test]
    fn password_without_a_value_is_a_usage_error() {
        let error =
            parse_args(&args(&["info", "in.pdf", "--password"])).expect_err("must require a value");
        assert_eq!(error.kind, "usage");
        assert!(
            error.message.contains("--password"),
            "got: {}",
            error.message
        );
    }

    #[test]
    fn password_value_is_captured_as_a_global() {
        let (_command, globals) =
            parse_args(&args(&["info", "--password", "hunter2", "in.pdf"])).expect("should parse");
        assert_eq!(globals.password.as_deref(), Some("hunter2"));
    }

    #[test]
    fn rejects_extra_positional_arguments() {
        let error =
            parse_args(&args(&["info", "a.pdf", "b.pdf"])).expect_err("extra positional must fail");
        assert_eq!(error.kind, "usage");
        assert!(error.message.contains("b.pdf"), "got: {}", error.message);
    }
}

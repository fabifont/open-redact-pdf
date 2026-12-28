//! Dev-only JSON wrapper around the engine, used by the differential
//! harness in tests/differential. Never published; see Cargo.toml.
//!
//! What `extract`, `search` and `apply` print is content of the document. The
//! report of an apply has in `targets` the text each target removed, which is
//! the very text that was to disappear: do not log it or keep it.

use std::process::ExitCode;

use std::cell::RefCell;

use open_redact_pdf::{
    DocumentSignatures, PdfCredential, PdfDocument, PdfError, PdfErrorDetails, RedactionPlan,
    ResourceLimits, limits,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// Error carried out of every fallible path in this tool.
///
/// `kind` is a bounded, machine-facing token assigned at the error site, so a
/// harness can group failures without parsing prose. It never embeds a path or
/// any other per-run value; `message` is the human-facing text and may.
#[derive(Debug)]
struct CliError {
    kind: &'static str,
    message: String,
    /// What the engine refused and why, when it was the engine.
    details: Option<Box<PdfErrorDetails>>,
}

impl CliError {
    /// Argument parsing failure.
    fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: "usage",
            message: message.into(),
            details: None,
        }
    }

    /// Filesystem read or write failure.
    fn io(message: impl Into<String>) -> Self {
        Self {
            kind: "io",
            message: message.into(),
            details: None,
        }
    }

    /// Redaction plan deserialization failure.
    fn plan_json(message: impl Into<String>) -> Self {
        Self {
            kind: "plan_json",
            message: message.into(),
            details: None,
        }
    }

    /// Engine-produced values that cannot be serialized, which is practically
    /// unreachable.
    fn output(error: serde_json::Error) -> Self {
        Self {
            kind: "engine",
            message: format!("cannot serialize result: {error}"),
            details: None,
        }
    }
}

/// Any failure reported by the engine facade.
impl From<PdfError> for CliError {
    fn from(error: PdfError) -> Self {
        Self {
            kind: "engine",
            message: error.to_string(),
            details: Some(Box::new(PdfErrorDetails::from(&error))),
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
        /// Plan options given as flags. They win over those of the file.
        options: Map<String, Value>,
        out: String,
        path: String,
    },
}

/// The plan option a flag of `apply` sets, and the value it takes: none for a
/// switch. `every_option_of_a_plan_has_a_flag` keeps this complete.
const PLAN_FLAGS: [(&str, &str, FlagValue); 11] = [
    ("--mode", "mode", FlagValue::Word),
    ("--fill-color", "fillColor", FlagValue::Color),
    ("--overlay-text", "overlayText", FlagValue::Word),
    ("--min-glyph-overlap", "minGlyphOverlap", FlagValue::Number),
    (
        "--unsupported-image-fallback",
        "unsupportedImageFallback",
        FlagValue::Word,
    ),
    (
        "--keep-annotations",
        "removeIntersectingAnnotations",
        FlagValue::Switch(false),
    ),
    ("--strip-metadata", "stripMetadata", FlagValue::Switch(true)),
    (
        "--strip-attachments",
        "stripAttachments",
        FlagValue::Switch(true),
    ),
    (
        "--strip-navigation",
        "stripNavigation",
        FlagValue::Switch(true),
    ),
    (
        "--sanitize-hidden-ocgs",
        "sanitizeHiddenOcgs",
        FlagValue::Switch(true),
    ),
    (
        "--allow-invalidating-signatures",
        "allowInvalidatingSignatures",
        FlagValue::Switch(true),
    ),
];

#[derive(Clone, Copy)]
enum FlagValue {
    Switch(bool),
    Word,
    Number,
    /// Three numbers from 0 to 255: `255,0,0`.
    Color,
}

impl FlagValue {
    fn read(self, name: &str, raw: Option<String>) -> Result<Value, CliError> {
        let raw = match (self, raw) {
            (Self::Switch(value), _) => return Ok(value.into()),
            (_, None) => {
                return Err(CliError::usage(format!(
                    "{name} requires a value; one that begins with -- is given as {name}=VALUE"
                )));
            }
            (_, Some(raw)) => raw,
        };
        match self {
            Self::Switch(_) | Self::Word => Ok(raw.into()),
            Self::Number => raw
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| CliError::usage(format!("{name} expects a number, got {raw}"))),
            Self::Color => {
                let channels: Result<Vec<u8>, _> = raw.split(',').map(str::parse).collect();
                match channels.as_deref() {
                    Ok([r, g, b]) => Ok(json!({ "r": r, "g": g, "b": b })),
                    _ => Err(CliError::usage(format!(
                        "{name} expects three numbers from 0 to 255 like 255,0,0, got {raw}"
                    ))),
                }
            }
        }
    }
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
        result.map_err(CliError::from)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Box<PdfErrorDetails>>,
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
    let mut options = Map::new();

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
                let (flag, attached) = match other.split_once('=') {
                    Some((flag, value)) => (flag, Some(value.to_string())),
                    None => (other, None),
                };
                let (name, option, value) = PLAN_FLAGS
                    .iter()
                    .find(|(name, _, _)| *name == flag)
                    .ok_or_else(|| CliError::usage(format!("unknown flag {flag}")))?;
                let raw = match (value, attached) {
                    (FlagValue::Switch(_), Some(_)) => {
                        return Err(CliError::usage(format!("{name} takes no value")));
                    }
                    (FlagValue::Switch(_), None) => None,
                    (_, Some(attached)) => Some(attached).filter(|value| !value.is_empty()),
                    // A flag here means that the value was forgotten, and a
                    // switch must not vanish into a label.
                    (_, None) => {
                        index += 1;
                        args.get(index)
                            .filter(|value| !value.starts_with("--"))
                            .cloned()
                    }
                };
                options.insert((*option).to_string(), value.read(name, raw)?);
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

    if subcommand != "apply" && !options.is_empty() {
        return Err(CliError::usage("plan options go with apply only"));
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
            options,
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
    .map_err(CliError::output)?;
    println!("{rendered}");
    Ok(())
}

/// The path of a name in `given` that is not in `read`, which is what the
/// engine made of it. Reading a plan passes over names it does not know, and a
/// misspelled option would do nothing without a word.
fn unknown_name(given: &Value, read: &Value) -> Option<String> {
    let below = |name: String, given, read| match read {
        // Some known names are left out of what is written when they are null.
        None if given == &Value::Null => None,
        None => Some(name),
        Some(read) => unknown_name(given, read).map(|rest| format!("{name}.{rest}")),
    };
    match given {
        Value::Object(fields) => fields
            .iter()
            .find_map(|(name, value)| below(name.clone(), value, read.get(name))),
        Value::Array(entries) => entries
            .iter()
            .enumerate()
            .find_map(|(index, value)| below(index.to_string(), value, read.get(index))),
        _ => None,
    }
}

fn run(command: Command, globals: &Globals) -> Result<(), CliError> {
    match command {
        Command::Info { path } => {
            let document = open(&path, globals)?;
            let mut pages = Vec::new();
            for index in 0..document.page_count() {
                let size = document.page_size(index)?;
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
        Command::Apply {
            plan,
            options,
            out,
            path,
        } => {
            let mut document = open(&path, globals)?;
            let plan_bytes = std::fs::read(&plan)
                .map_err(|error| CliError::io(format!("cannot read {plan}: {error}")))?;
            let not_a_plan = |error: serde_json::Error| {
                CliError::plan_json(format!("cannot parse plan {plan}: {error}"))
            };
            // Read as a plan first, for the line and column in the message.
            let read = serde_json::from_slice::<RedactionPlan>(&plan_bytes).map_err(not_a_plan)?;
            let mut merged: Map<String, Value> =
                serde_json::from_slice(&plan_bytes).map_err(not_a_plan)?;
            let read = serde_json::to_value(read).map_err(CliError::output)?;
            if let Some(name) = unknown_name(&Value::Object(merged.clone()), &read) {
                return Err(CliError::plan_json(format!(
                    "cannot use plan {plan}: it has no `{name}`"
                )));
            }
            merged.extend(options);
            let plan: RedactionPlan = serde_json::from_value(merged.into())
                .map_err(|error| CliError::usage(format!("cannot use a plan option: {error}")))?;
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
        Err(CliError {
            kind,
            message,
            details,
        }) => {
            let body = ErrorOutput {
                error: ErrorBody {
                    kind,
                    message,
                    details,
                },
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
    use super::{Command, Globals, PLAN_FLAGS, parse_args, run};
    use open_redact_pdf::RedactionPlan;
    use serde_json::json;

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

    /// One of each option in a plan, as the engine writes it out.
    #[test]
    fn every_option_of_a_plan_has_a_flag() {
        let plan = serde_json::to_value(RedactionPlan::default()).expect("serializes");
        let mut options: Vec<&str> = plan
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .filter(|name| *name != "targets")
            .collect();
        let mut flags: Vec<&str> = PLAN_FLAGS.iter().map(|(_, option, _)| *option).collect();
        options.sort_unstable();
        flags.sort_unstable();
        assert_eq!(flags, options);
    }

    #[test]
    fn plan_flags_carry_their_values() {
        let (command, _) = parse_args(&args(&[
            "apply",
            "--plan",
            "p.json",
            "--out",
            "o.pdf",
            "--min-glyph-overlap",
            "0.2",
            "--strip-navigation",
            "--keep-annotations",
            "--fill-color",
            "1,2,3",
            "--mode",
            "redact",
            "in.pdf",
        ]))
        .expect("should parse");
        let Command::Apply { options, path, .. } = command else {
            panic!("expected Apply, got {command:?}");
        };
        assert_eq!(path, "in.pdf");
        assert_eq!(
            serde_json::Value::Object(options),
            json!({
                "minGlyphOverlap": 0.2,
                "stripNavigation": true,
                "removeIntersectingAnnotations": false,
                "fillColor": { "r": 1, "g": 2, "b": 3 },
                "mode": "redact",
            })
        );
    }

    #[test]
    fn a_plan_flag_that_makes_no_sense_is_a_usage_error() {
        for bad in [
            &["--min-glyph-overlap", "much"][..],
            &["--min-glyph-overlap", "nan"],
            &["--fill-color", "1,2"],
            &["--fill-color", "1,2,256"],
            &["--mode"],
            &["--overlay-text", "--strip-metadata"],
            &["--strip-metadata=no"],
            &["--mode="],
        ] {
            let mut values = vec!["apply", "--plan", "p", "--out", "o", "in.pdf"];
            values.extend(bad);
            let error = parse_args(&args(&values)).expect_err("must fail");
            assert_eq!(error.kind, "usage", "{bad:?}");
        }
        let error = parse_args(&args(&["info", "--strip-metadata", "in.pdf"]))
            .expect_err("only apply takes plan options");
        assert_eq!(error.kind, "usage");
    }

    #[test]
    fn a_text_that_looks_like_a_flag_is_given_with_an_equals_sign() {
        let (command, _) = parse_args(&args(&[
            "apply",
            "--plan",
            "p",
            "--out",
            "o",
            "--overlay-text=--a=b",
            "in.pdf",
        ]))
        .expect("should parse");
        let Command::Apply { options, .. } = command else {
            panic!("expected Apply, got {command:?}");
        };
        assert_eq!(options["overlayText"], "--a=b");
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

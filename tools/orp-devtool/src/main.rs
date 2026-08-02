//! Dev-only JSON wrapper around the engine, used by the differential
//! harness in tests/differential. Never published; see Cargo.toml.

use std::process::ExitCode;

use open_redact_pdf::{PdfDocument, RedactionPlan};
use serde::Serialize;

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
}

#[derive(Serialize)]
struct ErrorBody {
    kind: String,
    message: String,
}

#[derive(Serialize)]
struct ErrorOutput {
    error: ErrorBody,
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut rest: Vec<&String> = Vec::new();
    let mut page: Option<String> = None;
    let mut query: Option<String> = None;
    let mut plan: Option<String> = None;
    let mut out: Option<String> = None;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let mut take_value = |name: &str| -> Result<String, String> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{name} requires a value"))
        };
        match arg {
            "--page" => page = Some(take_value("--page")?),
            "--query" => query = Some(take_value("--query")?),
            "--plan" => plan = Some(take_value("--plan")?),
            "--out" => out = Some(take_value("--out")?),
            "--pretty" | "--password" => {
                if arg == "--password" {
                    index += 1;
                }
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown flag {other}"));
            }
            _ => rest.push(&args[index]),
        }
        index += 1;
    }

    let subcommand = rest
        .first()
        .ok_or_else(|| "expected a subcommand".to_string())?
        .as_str();
    let path = rest
        .get(1)
        .map(|value| value.to_string())
        .ok_or_else(|| "expected a pdf path".to_string())?;

    match subcommand {
        "info" => Ok(Command::Info { path }),
        "extract" => {
            let page = match page.as_deref() {
                None | Some("all") => None,
                Some(value) => Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| format!("--page expects a number or all, got {value}"))?,
                ),
            };
            Ok(Command::Extract { page, path })
        }
        "search" => Ok(Command::Search {
            page: page
                .ok_or_else(|| "search requires --page".to_string())?
                .parse::<usize>()
                .map_err(|_| "--page expects a number".to_string())?,
            query: query.ok_or_else(|| "search requires --query".to_string())?,
            path,
        }),
        "apply" => Ok(Command::Apply {
            plan: plan.ok_or_else(|| "apply requires --plan".to_string())?,
            out: out.ok_or_else(|| "apply requires --out".to_string())?,
            path,
        }),
        other => Err(format!("unknown subcommand {other}")),
    }
}

fn parse_globals(args: &[String]) -> Globals {
    let mut globals = Globals::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--pretty" => globals.pretty = true,
            "--password" => {
                index += 1;
                globals.password = args.get(index).cloned();
            }
            _ => {}
        }
        index += 1;
    }
    globals
}

fn open(path: &str, globals: &Globals) -> Result<PdfDocument, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    match globals.password.as_deref() {
        Some(password) => PdfDocument::open_with_password(&bytes, password.as_bytes()),
        None => PdfDocument::open(&bytes),
    }
    .map_err(|error| format!("{error}"))
}

fn emit<T: Serialize>(value: &T, pretty: bool) -> Result<(), String> {
    let rendered = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| format!("{error}"))?;
    println!("{rendered}");
    Ok(())
}

fn run(command: Command, globals: &Globals) -> Result<(), String> {
    match command {
        Command::Info { path } => {
            let document = open(&path, globals)?;
            let mut pages = Vec::new();
            for index in 0..document.page_count() {
                let size = document.page_size(index).map_err(|e| format!("{e}"))?;
                pages.push(PageSummary {
                    index,
                    width: size.width,
                    height: size.height,
                });
            }
            emit(
                &InfoOutput {
                    page_count: document.page_count(),
                    pages,
                },
                globals.pretty,
            )
        }
        Command::Extract { page, path } => {
            let document = open(&path, globals)?;
            match page {
                Some(index) => {
                    let text = document.extract_text(index).map_err(|e| format!("{e}"))?;
                    emit(&text, globals.pretty)
                }
                None => {
                    let mut all = Vec::new();
                    for index in 0..document.page_count() {
                        all.push(document.extract_text(index).map_err(|e| format!("{e}"))?);
                    }
                    emit(&all, globals.pretty)
                }
            }
        }
        Command::Search { page, query, path } => {
            let document = open(&path, globals)?;
            let matches = document
                .search_text(page, &query)
                .map_err(|e| format!("{e}"))?;
            emit(&matches, globals.pretty)
        }
        Command::Apply { plan, out, path } => {
            let mut document = open(&path, globals)?;
            let plan_bytes =
                std::fs::read(&plan).map_err(|error| format!("cannot read {plan}: {error}"))?;
            let plan: RedactionPlan =
                serde_json::from_slice(&plan_bytes).map_err(|error| format!("{error}"))?;
            let report = document
                .apply_redactions(plan)
                .map_err(|e| format!("{e}"))?;
            let saved = document.save().map_err(|e| format!("{e}"))?;
            std::fs::write(&out, saved).map_err(|error| format!("cannot write {out}: {error}"))?;
            emit(&report, globals.pretty)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let globals = parse_globals(&args);
    let result = parse_args(&args).and_then(|command| run(command, &globals));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let kind = message
                .split(':')
                .next()
                .unwrap_or("Error")
                .trim()
                .to_string();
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
    use super::{Command, parse_args};

    #[test]
    fn parses_extract_with_page_number() {
        let args = vec![
            "extract".to_string(),
            "--page".to_string(),
            "2".to_string(),
            "in.pdf".to_string(),
        ];
        let command = parse_args(&args).expect("extract should parse");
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
        let args = vec![
            "extract".to_string(),
            "--page".to_string(),
            "all".to_string(),
            "in.pdf".to_string(),
        ];
        match parse_args(&args).expect("extract all should parse") {
            Command::Extract { page, .. } => assert_eq!(page, None),
            other => panic!("expected Extract, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_subcommand() {
        let args = vec!["frobnicate".to_string(), "in.pdf".to_string()];
        let error = parse_args(&args).expect_err("unknown subcommand must fail");
        assert!(error.contains("frobnicate"), "got: {error}");
    }

    #[test]
    fn rejects_missing_path() {
        let args = vec!["info".to_string()];
        assert!(parse_args(&args).is_err());
    }
}

//! The offline commands: validate, plan, inspect/explain, plan-media and the
//! local profile store. They read JSON files and never contact the engine.

use mixyard::{
    Config, Inventory, MediaRequest, plan, plan_media,
    profiles::{self, Edit, Store},
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::{ffi::OsString, fs::File, io::BufReader, io::Write, path::Path};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliError {
    schema_version: u8,
    pub code: &'static str,
    pub message: String,
    pub exit_code: u8,
}

impl CliError {
    pub fn new(code: &'static str, message: impl Into<String>, exit_code: u8) -> Self {
        Self {
            schema_version: 2,
            code,
            message: message.into(),
            exit_code,
        }
    }

    /// This error with `more` after its message.
    pub fn and(mut self, more: &str) -> Self {
        self.message += more;
        self
    }

    pub fn io(error: impl std::fmt::Display) -> Self {
        Self::new("io-error", error.to_string(), 4)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Validation {
    schema_version: u8,
    mode: &'static str,
    valid: bool,
    config_revision: u64,
    mix_count: usize,
    output_count: usize,
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, CliError> {
    let file =
        File::open(path).map_err(|error| CliError::io(format!("{}: {error}", path.display())))?;
    serde_json::from_reader(BufReader::new(file)).map_err(|error| {
        let message = format!("{}: {error}", path.display());
        if error.is_io() {
            CliError::io(message)
        } else {
            CliError::new("invalid-json", message, 3)
        }
    })
}

pub fn write_json(output: &mut impl Write, value: &impl Serialize) -> Result<(), CliError> {
    serde_json::to_writer_pretty(&mut *output, value).map_err(CliError::io)?;
    writeln!(output).map_err(CliError::io)
}

/// Commands this module runs besides `profiles`.
pub const COMMANDS: [&str; 5] = ["validate", "plan", "inspect", "explain", "plan-media"];

/// `args` starts with the command name; the caller has matched it to one of
/// [`COMMANDS`] or `profiles`.
pub fn run(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let command = &args[0];
    if command == "profiles" {
        return run_profiles(&args[1..], output);
    }
    let expected = if command == "validate" {
        2
    } else if command == "plan-media" {
        4
    } else {
        3
    };
    if args.len() != expected {
        return Err(CliError::new("usage", crate::USAGE, 2));
    }
    let config: Config = read_json(Path::new(&args[1]))?;
    if command == "validate" {
        config
            .validate()
            .map_err(|error| CliError::new("invalid-policy", error, 3))?;
        return write_json(
            output,
            &Validation {
                schema_version: 2,
                mode: "validate",
                valid: true,
                config_revision: config.revision,
                mix_count: config.mixes.len(),
                output_count: config.outputs.len(),
            },
        );
    }
    let inventory: Inventory = read_json(Path::new(&args[2]))?;
    if command == "inspect" || command == "explain" {
        let inspection = mixyard::diagnostics::inspect(&config, &inventory);
        write_json(output, &inspection)?;
        return if inspection.plan_available {
            Ok(())
        } else {
            Err(CliError::new(
                "inspection-preflight-failed",
                "Inspection written to stdout; authoritative planner rejected input. No routing attempted.",
                3,
            ))
        };
    }
    if command == "plan-media" {
        let request: MediaRequest = read_json(Path::new(&args[3]))?;
        let result = plan_media(&config, &inventory, &request)
            .map_err(|error| CliError::new("invalid-policy", error, 3))?;
        return write_json(output, &result);
    }
    let result =
        plan(&config, &inventory).map_err(|error| CliError::new("invalid-policy", error, 3))?;
    write_json(output, &result)
}

impl From<profiles::Error> for CliError {
    fn from(error: profiles::Error) -> Self {
        Self::new(error.code, error.message, error.exit_code)
    }
}

fn run_profiles(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let (store_path, args) = if args.first().is_some_and(|a| a == "--store") {
        if args.len() < 3 {
            return Err(CliError::new("usage", crate::USAGE, 2));
        }
        (Some(Path::new(&args[1]).to_owned()), &args[2..])
    } else {
        (None, args)
    };
    let command = args.first().and_then(|a| a.to_str()).unwrap_or("");
    let valid_arity = match command {
        "list" | "show" => args.len() == 1,
        "save" => matches!(args.len(), 4 | 5),
        "rename" => args.len() == 4,
        "draft" | "load" | "preview" | "preview-profile" => args.len() == 3,
        "undo" | "preview-undo" => args.len() == 2,
        _ => false,
    };
    if !valid_arity {
        return Err(CliError::new("usage", crate::USAGE, 2));
    }
    let text = |i: usize| -> Result<String, CliError> {
        args[i].to_str().map(str::to_owned).ok_or_else(|| {
            CliError::new("usage", "Profile names, IDs and revisions must be UTF-8", 2)
        })
    };
    let expected = if matches!(command, "save" | "rename" | "draft" | "load" | "undo") {
        Some(text(1)?.parse::<u64>().map_err(|_| {
            CliError::new("usage", "Expected store revision must be a u64 integer", 2)
        })?)
    } else {
        None
    };
    let store = Store::new(match store_path {
        Some(p) => p,
        None => profiles::default_directory()?,
    })?;
    let snapshot = store.read()?;
    let (revision, result, sensitive) = match command {
        "preview" | "preview-profile" | "preview-undo" => {
            let candidate = match command {
                "preview" => read_json::<Config>(Path::new(&args[1]))?,
                "preview-profile" => snapshot.profile(&text(1)?)?.config.clone(),
                _ => snapshot
                    .previous_draft
                    .clone()
                    .ok_or_else(|| CliError::new("no-undo", "No previous validated draft", 3))?,
            };
            let inventory: Inventory = read_json(Path::new(
                &args[if command == "preview-undo" { 1 } else { 2 }],
            ))?;
            let preview = profiles::preview(&snapshot, &candidate, &inventory)?;
            let sensitive = serde_json::to_value(&preview.sensitive_paths).map_err(CliError::io)?;
            (
                snapshot.store_revision,
                serde_json::to_value(preview).map_err(CliError::io)?,
                sensitive,
            )
        }
        "list" | "show" => {
            let sensitive = snapshot
                .draft
                .as_ref()
                .map(profiles::sensitive_paths)
                .unwrap_or_default();
            let result = if command == "show" {
                serde_json::to_value(&snapshot).map_err(CliError::io)?
            } else {
                serde_json::json!({"profiles": snapshot.profiles.iter().map(|p| serde_json::json!({"id": p.id, "name": p.name})).collect::<Vec<_>>(),
                    "draftRevision": snapshot.draft.as_ref().map(|c| c.revision), "undoAvailable": snapshot.previous_draft.is_some()})
            };
            (
                snapshot.store_revision,
                result,
                serde_json::to_value(sensitive).map_err(CliError::io)?,
            )
        }
        _ => {
            let edit = match command {
                "save" => Edit::Save {
                    id: if args.len() == 5 {
                        Some(text(4)?)
                    } else {
                        None
                    },
                    name: text(2)?,
                    config: read_json(Path::new(&args[3]))?,
                },
                "rename" => Edit::Rename {
                    id: text(2)?,
                    name: text(3)?,
                },
                "draft" => Edit::Draft(read_json(Path::new(&args[2]))?),
                "load" => Edit::Load { id: text(2)? },
                _ => Edit::Undo,
            };
            let changed = store.edit(expected.unwrap(), edit)?;
            let config = if command == "save" {
                if args.len() == 5 {
                    Some(&changed.profile(&text(4)?)?.config)
                } else {
                    changed.profiles.last().map(|p| &p.config)
                }
            } else {
                changed.draft.as_ref()
            };
            let sensitive = config.map(profiles::sensitive_paths).unwrap_or_default();
            (
                changed.store_revision,
                serde_json::to_value(&changed).map_err(CliError::io)?,
                serde_json::to_value(sensitive).map_err(CliError::io)?,
            )
        }
    };
    let review_required = !sensitive.as_array().unwrap().is_empty()
        || result["affectedSensitivePathsBefore"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty());
    write_json(
        output,
        &serde_json::json!({
            "schemaVersion": 1, "mode": "local-profiles", "command": command,
            "storeRevision": revision, "result": result, "audioApplied": false,
            "confirmedWorkingSetup": null, "storedConsentIsFreshNativeConsent": false,
            "reviewRequiredBeforeApply": review_required,
            "sensitivePaths": sensitive,
        }),
    )
}

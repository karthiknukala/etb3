//! A Datalog relation backed by a configured executable and a JSON row protocol.
use crate::{Result, datalog::Row, providers::process};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub inputs: usize,
    pub outputs: usize,
    pub limits: process::Limits,
}

#[derive(Serialize)]
struct Call<'a> {
    relation: &'a str,
    inputs: &'a [String],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    rows: Vec<Row>,
}

impl Configuration {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path
            .parent()
            .ok_or("executable provider configuration has no parent")?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)?;
        config.program = base.join(&config.program);
        fs::metadata(&config.program)?;
        config.limits.validate()?;
        Ok(config)
    }

    pub fn query(&self, relation: &str, inputs: &[String]) -> Result<Vec<Row>> {
        if inputs.len() != self.inputs {
            return Err("executable provider received the wrong input arity".into());
        }
        let work = tempfile::tempdir()?;
        let request = work.path().join("request.json");
        fs::write(&request, serde_json::to_vec(&Call { relation, inputs })?)?;
        let output = self.limits.run(
            Command::new(&self.program)
                .current_dir(work.path())
                .env_clear()
                .envs(&self.environment)
                .args(&self.arguments)
                .stdin(fs::File::open(&request)?),
        )?;
        if !output.status.success() {
            return Err(format!(
                "provider {relation} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let answer: Answer = serde_json::from_slice(&output.stdout)?;
        if answer.rows.iter().any(|row| row.len() != self.outputs) {
            return Err(format!("provider {relation} returned the wrong output arity").into());
        }
        Ok(answer.rows)
    }
}

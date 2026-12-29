use crate::{
    Result,
    evidence::{digest, hex},
};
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
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub max_source_bytes: usize,
    pub limits: crate::providers::process::Limits,
}

#[derive(Serialize)]
pub struct Report {
    pub status: String,
    pub executable_sha256: String,
    pub source_sha256: String,
    pub arguments: Vec<String>,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Configuration {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path.parent().ok_or("ICS configuration has no parent")?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)?;
        config.executable = base.join(&config.executable).canonicalize()?;
        config.limits.validate()?;
        if config.max_source_bytes == 0 {
            return Err("ICS source byte limit must be positive".into());
        }
        Ok(config)
    }

    pub fn run(&self, source: &str) -> Result<Report> {
        if source.len() > self.max_source_bytes {
            return Err("ICS source exceeds the configured byte limit".into());
        }
        let work = tempfile::tempdir()?;
        let script = "query.ics";
        fs::write(work.path().join(script), source)?;
        let mut arguments = self.arguments.clone();
        arguments.push(script.into());
        let executable_sha256 = hex(&digest(&fs::read(&self.executable)?));
        let output = self.limits.batch(
            Command::new(&self.executable)
                .current_dir(work.path())
                .env_clear()
                .envs(&self.environment)
                .args(&arguments),
        )?;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(output.stderr)?;
        let status = if !output.status.success()
            || stdout
                .lines()
                .any(|line| line.trim_start().starts_with(":error"))
        {
            "error"
        } else {
            stdout
                .lines()
                .rev()
                .filter_map(|line| {
                    let mut tokens = line.split_ascii_whitespace();
                    if tokens.next() != Some(":ok") {
                        return None;
                    }
                    match tokens.next()?.rsplit_once(':')?.1 {
                        "sat" => Some("sat"),
                        "unsat" => Some("unsat"),
                        _ => None,
                    }
                })
                .next()
                .unwrap_or("transcript")
        };
        Ok(Report {
            status: status.into(),
            executable_sha256,
            source_sha256: hex(&digest(source.as_bytes())),
            arguments,
            exit_code: output.status.code(),
            stdout,
            stderr,
        })
    }
}

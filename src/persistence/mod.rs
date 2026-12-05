use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use tempfile::NamedTempFile;

pub(crate) mod session_codec;
pub(crate) mod session_store;
pub(crate) mod settings_store;

fn write_json_atomically(path: &Path, value: &impl Serialize, kind: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| anyhow!("{kind} path has no parent directory"))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create {kind} directory {}", parent.display()))?;

    let serialized =
        serde_json::to_vec_pretty(value).with_context(|| format!("serialize {kind}"))?;
    let mut temporary = NamedTempFile::new_in(parent)
        .with_context(|| format!("create temporary {kind} in {}", parent.display()))?;
    temporary
        .write_all(&serialized)
        .with_context(|| format!("write temporary {kind}"))?;
    temporary
        .flush()
        .with_context(|| format!("flush temporary {kind}"))?;
    temporary
        .as_file()
        .sync_all()
        .with_context(|| format!("sync temporary {kind}"))?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("replace {kind} file {}", path.display()))?;
    Ok(())
}

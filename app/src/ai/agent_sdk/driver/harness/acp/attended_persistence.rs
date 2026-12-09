use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ai_types::AIConversationId;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::Source;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Session {
    pub(super) id: String,
    pub(super) task_id: String,
    pub(super) user_history: Vec<[u8; 32]>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) enum TurnState {
    Interrupted,
    Stopped,
    Completed,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Conversation {
    pub(super) source: Source,
    pub(super) previous: Option<AIConversationId>,
    pub(super) session: Session,
    pub(super) turn_state: TurnState,
}

impl Conversation {
    pub(super) fn load(root: &Path, id: AIConversationId) -> Result<Option<Self>> {
        let bytes = match fs::read(path(root, id)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read Pi recovery state"),
        };
        let saved: Self = serde_json::from_slice(&bytes).context("decode Pi recovery state")?;
        ensure!(
            saved.source.id == id,
            "Pi recovery conversation ID mismatch"
        );
        ensure!(
            saved.source.cwd.is_absolute() && !saved.session.user_history.is_empty(),
            "invalid Pi recovery state"
        );
        Ok(Some(saved))
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root).context("create Pi recovery directory")?;
        let mut temporary = NamedTempFile::new_in(root).context("create Pi recovery file")?;
        serde_json::to_writer(temporary.as_file_mut(), self).context("write Pi recovery state")?;
        temporary
            .as_file()
            .sync_all()
            .context("sync Pi recovery state")?;
        temporary
            .persist(path(root, self.source.id))
            .context("replace Pi recovery state")?;
        Ok(())
    }

    pub(super) fn remove(root: &Path, id: AIConversationId) -> Result<()> {
        match fs::remove_file(path(root, id)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("remove rejected Pi recovery state"),
        }
    }
}

fn path(root: &Path, id: AIConversationId) -> PathBuf {
    root.join(format!("{id}.json"))
}

pub(super) fn state_dir() -> PathBuf {
    std::env::var_os("WARP_PI_STATE_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            warp_core::paths::secure_state_dir()
                .unwrap_or_else(warp_core::paths::state_dir)
                .join("attended-pi-v1")
        })
}

pub(super) fn reserve_submission(path: &Path, digest: &[u8; 32]) -> Result<()> {
    use std::io::Write as _;

    let directory = path.parent().expect("receipt directory");
    fs::create_dir_all(directory)?;
    let mut file = NamedTempFile::new_in(directory)?;
    file.write_all(digest)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SubmissionState {
    Unknown,
    Starting,
    Running,
    NeedsInput,
    Cancelling,
    Completed,
    Cancelled,
    Stopped,
    Interrupted,
    FailedToStart,
}

pub(super) fn submission_state(path: &Path) -> Result<Option<SubmissionState>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    match fs::read(path.with_extension("outcome")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Some(SubmissionState::Unknown)),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn save_submission_state(path: &Path, state: SubmissionState) -> Result<()> {
    let directory = path.parent().expect("receipt directory");
    let mut file = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), &state)?;
    file.as_file().sync_all()?;
    file.persist(path.with_extension("outcome"))?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Start {
    pub(super) conversation: AIConversationId,
    pub(super) cwd: PathBuf,
}

fn start_path(root: &Path, request_id: uuid::Uuid) -> PathBuf {
    root.join("starts").join(format!("{request_id}.json"))
}

pub(super) fn load_start(root: &Path, request_id: uuid::Uuid) -> Result<Option<Start>> {
    match fs::read(start_path(root, request_id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn reserve_start(root: &Path, request_id: uuid::Uuid, start: &Start) -> Result<()> {
    let path = start_path(root, request_id);
    let directory = path.parent().expect("start directory");
    fs::create_dir_all(directory)?;
    let mut file = NamedTempFile::new_in(directory)?;
    serde_json::to_writer(file.as_file_mut(), start)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

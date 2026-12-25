//! Everything that the page of a Social Poster window can ask for.
//!
//! A command works on the session of the window that called it, which the page can't choose. It
//! accepts only the identifiers of that session, never paths, addresses or tokens. What it
//! copies comes from Companion, not from the page.
//!
//! These are async because Tauri runs synchronous commands inside a WebView event handler.

use std::fmt;
use std::sync::Arc;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use tauri::async_runtime::spawn_blocking;
use tauri::ipc::Response;
use tauri::{AppHandle, Manager, Url, WebviewWindow};

use super::clipboard::{self, ClipboardError};
use super::posting::PostingView;
use super::preview::{self, NoPreview, Previews};
use super::release_link::{Choice, LinkView};
use super::session::{Decision, Prepared, SessionId};
use super::state::Platform;
use super::views::{Field, Snapshot, Unknown, Views};
use super::window;
use crate::guard;
use crate::open_locally;

#[derive(Debug, PartialEq, Eq)]
pub enum SocialError {
    Unauthorized,
    Unknown,
    /// A preview was asked for, but the file can't be used any more.
    FileUnavailable,
    NoPreview,
    /// Drags start in another way on this platform.
    Unsupported,
    #[cfg_attr(not(windows), allow(dead_code))]
    DragRunning,
    /// All files are the user's own, or Companion's downloads are gone.
    NoDownloads,
    FolderNotOpened,
    Clipboard(ClipboardError),
}

impl SocialError {
    fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Unknown => "unknown",
            Self::FileUnavailable => "file_unavailable",
            Self::NoPreview => "no_preview",
            Self::Unsupported => "unsupported",
            Self::DragRunning => "drag_running",
            Self::NoDownloads => "no_downloads",
            Self::FolderNotOpened => "folder_not_opened",
            Self::Clipboard(_) => "clipboard",
        }
    }
}

impl fmt::Display for SocialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "Not allowed.",
            Self::Unknown => "This isn’t available any more.",
            Self::FileUnavailable => "This file isn’t available any more.",
            Self::NoPreview => "There is no preview of this file.",
            Self::Unsupported => "Drags start in another way on this system.",
            Self::DragRunning => "Another drag is still running.",
            Self::NoDownloads => "Companion has no downloaded files for this post.",
            Self::FolderNotOpened => "The folder couldn’t be opened. Try again.",
            Self::Clipboard(error) => return error.fmt(f),
        })
    }
}

impl Serialize for SocialError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut error = serializer.serialize_struct("SocialError", 2)?;
        error.serialize_field("code", self.code())?;
        error.serialize_field("message", &self.to_string())?;
        error.end()
    }
}

impl From<Unknown> for SocialError {
    fn from(_: Unknown) -> Self {
        Self::Unknown
    }
}

impl From<NoPreview> for SocialError {
    fn from(_: NoPreview) -> Self {
        Self::NoPreview
    }
}

/// The session of the window that called, if its page is Companion's own. Like in
/// `crate::commands`, this repeats what the capability already enforces.
fn authorize(label: &str, url: Option<&Url>) -> Result<SessionId, SocialError> {
    SessionId::of_window(label)
        .filter(|_| url.is_some_and(guard::is_social_poster_page))
        .ok_or(SocialError::Unauthorized)
}

fn authorized(window: &WebviewWindow) -> Result<(SessionId, Views), SocialError> {
    let session = authorize(window.label(), window.url().ok().as_ref())?;
    Ok((session, window.state::<Views>().inner().clone()))
}

/// Runs what may have to wait for a drive.
async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, SocialError> + Send + 'static,
) -> Result<T, SocialError> {
    spawn_blocking(task).await.unwrap_or(Err(SocialError::Unknown))
}

#[tauri::command]
pub async fn get_social_view(window: WebviewWindow) -> Result<Snapshot, SocialError> {
    let (session, views) = authorized(&window)?;
    blocking(move || Ok(views.snapshot(&session)?)).await
}

/// The post is on screen. Only now the server is told that it is ready.
#[tauri::command]
pub async fn confirm_social_view(window: WebviewWindow) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    Ok(views.confirm_shown(&session)?)
}

/// The page only says which button it was. What that allows was fixed when Companion asked.
#[tauri::command]
pub async fn answer_social_question(
    window: WebviewWindow,
    question: String,
    decision: Decision,
) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    Ok(views.answer(&session, &question, decision)?)
}

/// Like the button in the title bar, this cancels whatever isn't ready yet.
#[tauri::command]
pub async fn close_social_window(window: WebviewWindow) -> Result<(), SocialError> {
    authorized(&window)?;
    window.close().map_err(|_| SocialError::Unknown)
}

#[tauri::command]
pub async fn copy_social_text(
    app: AppHandle,
    window: WebviewWindow,
    platform: Platform,
    field: Field,
) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    let text = views.post(&session)?.text(platform, field)?.to_owned();
    copy(&app, text).await
}

#[tauri::command]
pub async fn copy_social_report(app: AppHandle, window: WebviewWindow) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    copy(&app, views.report(&session)?).await
}

async fn copy(app: &AppHandle, text: String) -> Result<(), SocialError> {
    clipboard::copy(app, text).await.map_err(SocialError::Clipboard)
}

/// Answers with the bytes of a PNG image.
#[tauri::command]
pub async fn get_social_preview(
    window: WebviewWindow,
    asset: String,
) -> Result<Response, SocialError> {
    let (session, views) = authorized(&window)?;
    let previews = window.state::<Previews>();
    let _worker = previews.worker().await?;
    // Only now, because the window may have closed while this waited.
    blocking(move || preview_of(&views, &session, &asset)).await.map(Response::new)
}

fn preview_of(views: &Views, session: &SessionId, asset: &str) -> Result<Vec<u8>, SocialError> {
    let post = views.post(session)?;
    let asset = post.asset(asset)?;
    if preview::Kind::of(asset) != preview::Kind::Image {
        return Err(SocialError::NoPreview);
    }
    let files = post.files(&[asset.id]).map_err(|_| SocialError::FileUnavailable)?;
    let file = files.first().ok_or(SocialError::Unknown)?;
    Ok(preview::create(file)?)
}

/// Linux: tells what the press that just happened would drag, which is nothing if it wasn't on
/// a file.
#[tauri::command]
pub async fn arm_social_drag(
    window: WebviewWindow,
    platform: Platform,
    press: u64,
    assets: Vec<String>,
) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    let assets = views.ready_post(&session)?.select(platform, &assets)?;
    #[cfg(target_os = "linux")]
    {
        window::arm_drag(window.app_handle(), &session, press, assets);
        Ok(())
    }
    #[cfg(windows)]
    {
        let _ = (press, assets);
        Err(SocialError::Unsupported)
    }
}

/// Windows: drags the files because the pointer moved far enough with the button down.
#[tauri::command]
pub async fn start_social_drag(
    window: WebviewWindow,
    platform: Platform,
    assets: Vec<String>,
) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    let assets = views.ready_post(&session)?.select(platform, &assets)?;
    #[cfg(windows)]
    {
        if window::start_drag(window.app_handle(), session, assets).await {
            Ok(())
        } else {
            Err(SocialError::DragRunning)
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = assets;
        Err(SocialError::Unsupported)
    }
}

/// Opens Companion's own folder with the downloads of this session, never one of the user's.
#[tauri::command]
pub async fn open_social_downloads(window: WebviewWindow) -> Result<(), SocialError> {
    let (session, views) = authorized(&window)?;
    blocking(move || {
        let folder = downloads_of(&views, &session)?;
        open_locally::open_folder(&folder).map_err(|_| SocialError::FolderNotOpened)
    })
    .await
}

fn downloads_of(views: &Views, session: &SessionId) -> Result<std::path::PathBuf, SocialError> {
    views.ready_post(session)?.downloads().map_err(|_| SocialError::NoDownloads)
}

/// Runs a request about the post of the window that called. The post stays in use until the
/// request has ended, so a reset waits for that. Nothing else waits for it.
async fn publishing<T: Send + 'static>(
    window: &WebviewWindow,
    request: impl FnOnce(Arc<Prepared>) -> Result<T, Unknown> + Send + 'static,
) -> Result<T, SocialError> {
    let (session, views) = authorized(window)?;
    let post = views.ready_post(&session)?;
    blocking(move || Ok(request(post)?)).await
}

/// Asks the server for the release link, again if necessary. `draft` is what the user has
/// entered but not saved.
#[tauri::command]
pub async fn load_social_release_link(
    window: WebviewWindow,
    draft: Option<String>,
) -> Result<LinkView, SocialError> {
    publishing(&window, move |post| Ok(post.release_link.load(&post, draft.as_deref()))).await
}

/// Saves the release link, or clears it if `link` is blank.
#[tauri::command]
pub async fn save_social_release_link(
    window: WebviewWindow,
    link: String,
) -> Result<LinkView, SocialError> {
    publishing(&window, move |post| Ok(post.release_link.save(&post, &link))).await
}

/// Someone else has changed the release link, and the user has decided between theirs and `link`.
#[tauri::command]
pub async fn resolve_social_link_conflict(
    window: WebviewWindow,
    choice: Choice,
    link: String,
) -> Result<LinkView, SocialError> {
    publishing(&window, move |post| Ok(post.release_link.resolve(&post, choice, &link))).await
}

/// Asks the server which platforms are posted.
#[tauri::command]
pub async fn check_social_posting(window: WebviewWindow) -> Result<PostingView, SocialError> {
    publishing(&window, move |post| Ok(post.posting.check(&post))).await
}

/// The user says that they have published the post on `platform`.
#[tauri::command]
pub async fn confirm_social_posted(
    window: WebviewWindow,
    platform: Platform,
) -> Result<PostingView, SocialError> {
    publishing(&window, move |post| post.posting.confirm(&post, platform)).await
}

/// Like [`confirm_social_posted`], but first asks whether the server knows already.
#[tauri::command]
pub async fn retry_social_confirmation(
    window: WebviewWindow,
    platform: Platform,
) -> Result<PostingView, SocialError> {
    publishing(&window, move |post| post.posting.retry(&post, platform)).await
}

#[cfg(test)]
mod tests;

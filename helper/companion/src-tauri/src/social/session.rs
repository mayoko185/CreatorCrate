//! One Social Poster link, from the question whether to trust its server to a post that is
//! ready for publishing by hand.
//!
//! The order is that of the older helper: the server learns that every platform is `staging`
//! before Companion looks for the first file, and that it is `ready` only after all files were
//! checked again and the user can see the post.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::api::{Asset, Client, Content, NoResult, Preparation, Publishing, Redeemed};
use super::failure::{Failure, MediaFailure};
use super::media::{Media, MediaProvenance, Original, folder_around, is_unchanged};
use super::poster::Registration;
use super::posting::Posting;
use super::release_link::ReleaseLink;
use super::request::Request;
use super::staging::{StagedFiles, Staging, is_session_name};
use super::state::{Platform, Progress, Status};
use super::transport::{Cancellation, Lookup, Method, REQUEST_TIMEOUT, Server};
use super::trust::{Folder, TrustStore};
use crate::diagnostics::note;
use crate::origin::InstallOrigin;
use crate::paths::Paths;

const MAX_TOTAL: u64 = 8 * 1024 * 1024 * 1024;
/// For telling the server about a failure. A reset waits for this.
const REPORT_TIME: Duration = Duration::from_secs(4);
const ANSWER_INTERVAL: Duration = Duration::from_millis(100);
const WINDOW_PREFIX: &str = "social-";

/// Names one session in Companion. It has nothing to do with the server's session, so it may
/// appear in window labels and messages.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    pub fn random() -> Self {
        Self(format!("{:032x}", u128::from_ne_bytes(random_bytes())))
    }

    /// The session whose window has this label.
    pub fn of_window(label: &str) -> Option<Self> {
        let name = label.strip_prefix(WINDOW_PREFIX)?;
        is_session_name(name).then(|| Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn window_label(&self) -> String {
        format!("{WINDOW_PREFIX}{}", self.0)
    }
}

/// From the random generator of the operating system.
fn random_bytes() -> [u8; 16] {
    let mut bytes = [0; 16];
    #[cfg(windows)]
    let filled = {
        use windows::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok()
    };
    #[cfg(unix)]
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut source| std::io::Read::read_exact(&mut source, &mut bytes))
        .is_ok();
    if !filled {
        // Its keys come from the system as well.
        use std::hash::{BuildHasher, RandomState};
        for half in bytes.chunks_mut(8) {
            half.copy_from_slice(&RandomState::new().hash_one("session").to_ne_bytes());
        }
    }
    bytes
}

/// Something only the user can decide. Without a decision nothing is trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// May this server use Social Poster? Nothing has been sent to it yet. If denied, the link
    /// stays unused.
    TrustServer { server: InstallOrigin },
    /// May this server use the original files in this folder? If denied, Companion downloads
    /// them instead.
    TrustFolder {
        server: InstallOrigin,
        /// Of the project.
        folder: String,
        /// The folder of all projects, if the user can allow that instead. See
        /// [`folder_around`].
        parent: Option<String>,
    },
}

impl Question {
    /// Whether `decision` is an answer to this question at all.
    pub fn accepts(&self, decision: Decision) -> bool {
        match (decision, self) {
            (Decision::Decline, _)
            | (Decision::AllowServer, Self::TrustServer { .. })
            | (Decision::AllowProject, Self::TrustFolder { .. }) => true,
            (Decision::AllowParent, Self::TrustFolder { parent, .. }) => parent.is_some(),
            _ => false,
        }
    }
}

/// All that a page can say about a [`Question`]. Which server or folder it means, Companion
/// knows itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    AllowServer,
    /// The folder of all projects.
    AllowParent,
    /// Only the folder of this project.
    AllowProject,
    Decline,
}

/// Takes the user's decision. Dropping this without one means [`Decision::Decline`].
pub struct Reply(mpsc::Sender<Decision>);

impl Reply {
    pub fn decide(self, decision: Decision) {
        // The session may have been cancelled in the meantime.
        let _ = self.0.send(decision);
    }
}

/// What the user can be told while a session prepares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Is the server trusted, and where is it?
    Checking,
    /// Exchanges the link for the post.
    Connecting,
    /// So many of the files are there.
    Files { done: usize, total: usize },
    /// The next one comes from the server.
    Downloading { done: usize, total: usize },
    /// Everything is there and gets shown.
    Finishing,
}

/// Shows sessions to the user, with a window for each. See `views`.
///
/// Every method is called on the session's own background thread. Sessions run at the same time
/// and don't wait for each other.
pub trait Presenter: Send + Sync + 'static {
    /// Called first. Returns once the user can see that something happens for `server`, which
    /// is missing if the link doesn't tell. If this fails, nothing has been sent to anyone.
    fn open(&self, session: &SessionId, server: Option<&InstallOrigin>) -> Result<(), Failure>;
    /// There is no window that could show this failure, so it needs another way.
    fn alert(&self, failure: Failure);
    fn ask(&self, session: &SessionId, question: Question, reply: Reply);
    fn progress(&self, session: &SessionId, step: Step);
    /// Shows the post, and returns `true` once the user really can work with it. The files stay
    /// in use until every clone of `prepared` is dropped, so the window has to keep one. If this
    /// returns `false`, the preparation has failed.
    fn present(&self, prepared: Arc<Prepared>) -> bool;
    /// The server knows that the post is ready. Only now it accepts [`Publishing`] requests.
    fn ready(&self, session: &SessionId);
    /// The session is over, before or after [`Self::present`]. `platform` is what the server was
    /// told to have failed, if anything.
    fn failed(&self, session: &SessionId, failure: Failure, platform: Option<Platform>);
    /// Companion is being reset. Closes all windows and drops every [`Prepared`].
    fn close_all(&self);
    /// Whether no window exists any more, which takes a moment after [`Self::close_all`]. Asks
    /// every window that is left to close again.
    fn all_closed(&self) -> bool;
}

/// What all sessions share.
pub struct Services {
    pub paths: Paths,
    pub trust: Arc<TrustStore>,
    pub staging: Arc<Staging>,
    pub lookup: Box<Lookup>,
}

/// A post with all its files.
pub struct Prepared {
    pub id: SessionId,
    pub release: u32,
    pub contents: Vec<Content>,
    /// For the release link and "Mark as posted".
    pub publishing: Publishing,
    pub release_link: ReleaseLink,
    pub posting: Posting,
    files: Files,
    /// Declared last, so that a reset only goes on once the files are closed.
    _registration: Arc<Registration>,
}

impl Prepared {
    pub fn server(&self) -> &InstallOrigin {
        self.files.client.origin()
    }

    /// See [`Client::publish`]. Closing the window and a reset end this at once, because it
    /// belongs to the same session as everything before.
    pub fn publish<T: DeserializeOwned, R>(
        &self,
        method: Method,
        end: &str,
        json: Option<&str>,
        accept: impl FnOnce(T) -> Option<R>,
    ) -> Result<R, NoResult> {
        let Files { client, cancellation, .. } = &self.files;
        client.publish(&self.publishing, method, end, json, accept, cancellation)
    }

    /// Where the file of an asset came from.
    pub fn provenance(&self, asset: u64) -> Option<MediaProvenance> {
        let found = self.files.found.lock().unwrap();
        found.get(&asset).map(|(_, media)| media.provenance)
    }

    /// The name of the file of an asset on this computer.
    pub fn file_name(&self, asset: u64) -> Option<String> {
        let found = self.files.found.lock().unwrap();
        let (_, media) = found.get(&asset)?;
        Some(media.path.file_name()?.to_string_lossy().into_owned())
    }

    /// Checks these files right before they are dragged or shown, and returns them in the same
    /// order. If one can't be used, none is returned.
    ///
    /// Never downloads anything: the server doesn't give out files any more once the post is
    /// ready.
    pub fn files(&self, assets: &[u64]) -> Result<Vec<PathBuf>, (u64, MediaFailure)> {
        let file = |id: &u64| self.files.current(*id).map_err(|failure| (*id, failure));
        assets.iter().map(file).collect()
    }

    /// Whether Companion has downloaded any of the files.
    pub fn has_downloads(&self) -> bool {
        let found = self.files.found.lock().unwrap();
        found.values().any(|(_, media)| media.provenance == MediaProvenance::Staged)
    }

    /// The directory with the downloads of this session, which is never one of the user's own.
    pub fn downloads(&self) -> Result<PathBuf, MediaFailure> {
        if !self.has_downloads() {
            return Err(MediaFailure::Missing);
        }
        self.files.staged.directory()
    }
}

/// The files of one session.
struct Files {
    paths: Paths,
    client: Client,
    preparation: Preparation,
    staged: StagedFiles,
    cancellation: Cancellation,
    found: Mutex<HashMap<u64, (Asset, Media)>>,
}

impl Files {
    fn known(&self, asset: u64) -> Result<(Asset, Media), MediaFailure> {
        self.found.lock().unwrap().get(&asset).cloned().ok_or(MediaFailure::Missing)
    }

    /// The file of `asset` if it is still what it was.
    fn current(&self, asset: u64) -> Result<PathBuf, MediaFailure> {
        let (asset, media) = self.known(asset)?;
        self.check(&asset, &media).map(|()| media.path)
    }

    /// The same, or a new download.
    fn ensure(&self, asset: u64) -> Result<PathBuf, Failure> {
        let (asset, media) = self.known(asset).map_err(Failure::Media)?;
        match self.check(&asset, &media) {
            Ok(()) => Ok(media.path),
            Err(MediaFailure::Missing | MediaFailure::SizeMismatch)
                if media.provenance == MediaProvenance::Staged =>
            {
                self.download(&asset)
            }
            Err(failure) => Err(Failure::Media(failure)),
        }
    }

    fn check(&self, asset: &Asset, media: &Media) -> Result<(), MediaFailure> {
        if media.provenance == MediaProvenance::Staged {
            return self.staged.check(asset, &media.path);
        }
        let original = Original::find(&self.paths, asset)?;
        if !self.client.trusts_folder(&original.folder) {
            return Err(MediaFailure::FolderNotTrusted);
        }
        if original.path != media.path {
            return Err(MediaFailure::Unsafe);
        }
        Ok(())
    }

    fn download(&self, asset: &Asset) -> Result<PathBuf, Failure> {
        self.cancellation.check()?;
        self.staged.store(asset, |file| {
            let write = |piece: &[u8]| {
                let written = file.write_all(piece);
                written.map_err(|_| Failure::Media(MediaFailure::StagingUnavailable))
            };
            self.client.download(&self.preparation, asset, write, &self.cancellation)
        })
    }
}

/// Runs a session until its post is ready, or tells the server and the user why it isn't.
///
/// The session stays registered until then, because a reset deletes the permission to talk to
/// the server right after the last one has ended.
pub fn run(services: &Services, presenter: &dyn Presenter, registration: Registration, request: &Request) {
    let registration = Arc::new(registration);
    let id = registration.id().clone();
    let session = Session {
        services,
        presenter,
        id: &id,
        cancellation: registration.cancellation(),
    };
    match session.run(&registration, request) {
        Ok(()) => {
            note(format_args!("Social Poster session ready"));
            presenter.ready(&id);
        }
        Err(Ended { failure, platform }) => {
            note(format_args!("Social Poster session ended: {}", failure.code()));
            presenter.failed(&id, failure, platform);
        }
    }
}

/// Why a session is over, and the platform to blame.
struct Ended {
    failure: Failure,
    platform: Option<Platform>,
}

impl From<Failure> for Ended {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            platform: None,
        }
    }
}

struct Session<'a> {
    services: &'a Services,
    presenter: &'a dyn Presenter,
    id: &'a SessionId,
    cancellation: Cancellation,
}

impl Session<'_> {
    fn run(&self, registration: &Arc<Registration>, request: &Request) -> Result<(), Ended> {
        self.presenter.progress(self.id, Step::Checking);
        let server = self.authorize(&request.server)?;
        self.presenter.progress(self.id, Step::Connecting);
        self.services.staging.sweep(SystemTime::now());
        let client = Client::new(server, self.services.trust.clone());
        let redeemed = client.redeem(&request.intent, &self.cancellation)?;

        let mut attempt = Attempt::new(client.clone(), &redeemed);
        let files = Files {
            paths: self.services.paths.clone(),
            client,
            preparation: redeemed.preparation.clone(),
            staged: self.services.staging.open(self.id.as_str()),
            cancellation: self.cancellation.clone(),
            found: Mutex::default(),
        };
        let mut prepared = None;
        let result = self.prepare(&mut attempt, files, redeemed, registration, &mut prepared);
        result.map_err(|failure| {
            if let Some(prepared) = &prepared {
                prepared.files.staged.discard();
            }
            attempt.report(failure);
            Ended {
                failure,
                platform: attempt.blamed(failure),
            }
        })
    }

    /// Nothing is sent to a server that the user doesn't trust, not even a connection attempt.
    fn authorize(&self, origin: &InstallOrigin) -> Result<Server, Failure> {
        self.cancellation.check()?;
        let trusted = self.services.trust.trusts_server(origin);
        if !trusted {
            let question = Question::TrustServer {
                server: origin.clone(),
            };
            if self.decide(question)? != Decision::AllowServer {
                return Err(Failure::ServerNotTrusted);
            }
        }
        let server = Server::look_up(origin, &*self.services.lookup)?;
        self.cancellation.check()?;
        if !trusted {
            self.services
                .trust
                .trust_server(origin)
                .map_err(|_| Failure::TrustNotSaved)?;
        }
        Ok(server)
    }

    fn decide(&self, question: Question) -> Result<Decision, Failure> {
        let (sender, answer) = mpsc::channel();
        self.presenter.ask(self.id, question, Reply(sender));
        loop {
            match answer.recv_timeout(ANSWER_INTERVAL) {
                Ok(decision) => return Ok(decision),
                Err(RecvTimeoutError::Disconnected) => {
                    self.cancellation.check()?;
                    return Ok(Decision::Decline);
                }
                Err(RecvTimeoutError::Timeout) => self.cancellation.check()?,
            }
        }
    }

    fn prepare(
        &self,
        attempt: &mut Attempt,
        files: Files,
        redeemed: Redeemed,
        registration: &Arc<Registration>,
        presented: &mut Option<Arc<Prepared>>,
    ) -> Result<(), Failure> {
        let collected = attempt
            .advance_all(Status::Staging, &self.cancellation)
            .and_then(|()| self.collect(attempt, &files, &redeemed.contents));
        if collected.is_err() {
            files.staged.discard();
        }
        collected?;

        let prepared = Arc::new(Prepared {
            id: self.id.clone(),
            release: redeemed.release,
            release_link: ReleaseLink::default(),
            posting: Posting::new(redeemed.contents.iter().map(|content| content.platform)),
            contents: redeemed.contents,
            publishing: redeemed.publishing,
            files,
            _registration: registration.clone(),
        });
        *presented = Some(prepared.clone());
        self.cancellation.check()?;
        self.presenter.progress(self.id, Step::Finishing);
        if !self.presenter.present(prepared) {
            // The user may just have closed the window.
            self.cancellation.check()?;
            return Err(Failure::NotPresented);
        }
        attempt.advance_all(Status::Ready, &self.cancellation)
    }

    /// Finds or downloads every file, then checks all of them once more, because the first may
    /// have changed while the last was being downloaded.
    fn collect(
        &self,
        attempt: &mut Attempt,
        files: &Files,
        contents: &[Content],
    ) -> Result<(), Failure> {
        let total = contents.iter().map(|content| content.assets.len()).sum();
        let mut done = 0;
        let mut staged = 0;
        let mut denied = Vec::new();
        for (index, content) in contents.iter().enumerate() {
            attempt.current = index;
            for asset in &content.assets {
                self.presenter.progress(self.id, Step::Files { done, total });
                self.cancellation.check()?;
                done += 1;
                let known = files.found.lock().unwrap().get(&asset.id).cloned();
                if let Some((known, _)) = known {
                    // The platforms share their files, so the descriptions have to agree.
                    if known != *asset {
                        return Err(Failure::InvalidAnswer);
                    }
                    continue;
                }
                let media = match self.original(files, asset, &mut denied)? {
                    Some(path) => Media {
                        path,
                        provenance: MediaProvenance::Local,
                    },
                    None => {
                        staged = asset.size.saturating_add(staged);
                        if staged > MAX_TOTAL {
                            return Err(Failure::Media(MediaFailure::TotalTooLarge));
                        }
                        let step = Step::Downloading { done: done - 1, total };
                        self.presenter.progress(self.id, step);
                        Media {
                            path: files.download(asset)?,
                            provenance: MediaProvenance::Staged,
                        }
                    }
                };
                files.found.lock().unwrap().insert(asset.id, (asset.clone(), media));
            }
        }
        self.presenter.progress(self.id, Step::Files { done, total });
        for (index, content) in contents.iter().enumerate() {
            attempt.current = index;
            for asset in &content.assets {
                files.ensure(asset.id)?;
            }
        }
        Ok(())
    }

    /// The original of `asset` if it is on this computer and the user allows its folder.
    fn original(
        &self,
        files: &Files,
        asset: &Asset,
        denied: &mut Vec<Folder>,
    ) -> Result<Option<PathBuf>, Failure> {
        let Ok(original) = Original::find(&files.paths, asset) else {
            return Ok(None);
        };
        if files.client.trusts_folder(&original.folder) {
            return Ok(Some(original.path));
        }
        // One question for each folder is enough.
        if denied.contains(&original.folder) {
            return Ok(None);
        }
        let parent = folder_around(&files.paths, &original.folder);
        let question = Question::TrustFolder {
            server: files.client.origin().clone(),
            folder: original.folder.location(),
            parent: parent.as_ref().map(Folder::location),
        };
        let allowed = match self.decide(question)? {
            Decision::AllowParent => parent,
            Decision::AllowProject => Some(original.folder.clone()),
            Decision::AllowServer | Decision::Decline => None,
        };
        // Much may have happened before the user answered. What is saved is what they saw.
        let saved = allowed.is_some_and(|folder| {
            let trust = &self.services.trust;
            is_unchanged(&files.paths, &folder)
                && trust.trust_folder(files.client.origin(), &folder).is_ok()
        });
        if !saved {
            denied.push(original.folder);
            return Ok(None);
        }
        Ok(match Original::find(&files.paths, asset) {
            Ok(now) if now == original && files.client.trusts_folder(&now.folder) => Some(now.path),
            _ => None,
        })
    }
}

/// What the server knows about the platforms of a session.
struct Attempt {
    client: Client,
    preparation: Preparation,
    platforms: Vec<Progress>,
    /// The platform that is to blame if something fails.
    current: usize,
}

impl Attempt {
    fn new(client: Client, redeemed: &Redeemed) -> Self {
        let platform = |content: &Content| Progress::new(content.platform);
        Self {
            client,
            preparation: redeemed.preparation.clone(),
            platforms: redeemed.contents.iter().map(platform).collect(),
            current: 0,
        }
    }

    fn advance_all(&mut self, next: Status, cancellation: &Cancellation) -> Result<(), Failure> {
        for index in 0..self.platforms.len() {
            self.current = index;
            self.advance(index, next, None, REQUEST_TIMEOUT, cancellation)?;
        }
        Ok(())
    }

    fn advance(
        &mut self,
        index: usize,
        next: Status,
        detail: Option<&'static str>,
        limit: Duration,
        cancellation: &Cancellation,
    ) -> Result<(), Failure> {
        let platform = &mut self.platforms[index];
        platform.check(next)?;
        self.client.set_status(
            &self.preparation,
            platform.platform,
            next,
            detail,
            limit,
            cancellation,
        )?;
        platform.advance(next)
    }

    /// The platform that [`Self::report`] calls failed.
    fn blamed(&self, failure: Failure) -> Option<Platform> {
        (failure != Failure::Cancelled).then(|| self.platforms[self.current].platform)
    }

    /// Ends the session on the server: the current platform has failed and the others are
    /// cancelled, or all are cancelled if the user wanted that. The user learns about the
    /// failure either way, so this doesn't fail itself.
    fn report(&mut self, failure: Failure) {
        let until = Instant::now() + REPORT_TIME;
        // The one of the session may be what ended it.
        let cancellation = Cancellation::default();
        for index in 0..self.platforms.len() {
            let failed = index == self.current && failure != Failure::Cancelled;
            let (status, detail) = match failed {
                true => (Status::Failed, Some(failure.code())),
                false => (Status::Cancelled, None),
            };
            let limit = until.saturating_duration_since(Instant::now());
            // Platforms that are ready already can't be taken back.
            if limit.is_zero() || self.platforms[index].check(status).is_err() {
                continue;
            }
            if let Err(error) = self.advance(index, status, detail, limit, &cancellation) {
                note(format_args!("Social Poster failure not reported: {}", error.code()));
            }
        }
    }
}

impl Client {
    fn trusts_folder(&self, folder: &Folder) -> bool {
        self.trust().trusts_folder(self.origin(), folder)
    }
}

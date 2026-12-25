//! What CreatorCrate and Companion say to each other, as defined by `src/routes/social-prep.js`.
//!
//! | Request | Token |
//! | --- | --- |
//! | `POST /social-prep/redeem` | the intent, in the body |
//! | `PATCH /social-prep/<session>/platforms/<platform>` | [`Preparation`] |
//! | `GET /social-prep/<session>/status` | [`Preparation`] |
//! | `GET /social-prep/<session>/assets/<asset>` | [`Preparation`] |
//! | `GET` and `PATCH /social-prep/<session>/release-link` | [`Publishing`], see `release_link` |
//! | `GET` and `POST /social-prep/<session>/platforms/<platform>/posted` | [`Publishing`], see `posting` |

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::failure::{Failure, Lapse, Lifetime, MediaFailure};
use super::secret::Secret;
use super::state::{Platform, Status};
use super::transport::{Answer, BodyError, Call, Cancellation, Method, REQUEST_TIMEOUT, Server};
use super::trust::TrustStore;
use crate::origin::InstallOrigin;

const MAX_CONTENT: usize = 8 * 1024 * 1024;
const MAX_JSON: usize = 1024 * 1024;
/// For the release link and posting confirmations.
const MAX_PUBLISHING: usize = 64 * 1024;
pub const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
/// `MANUAL_CONFIRMATION_HOURS`. The server doesn't tell when it ends.
const PUBLISHING_TIME: Duration = Duration::from_secs(24 * 60 * 60);

/// The server's token for one session, until one of its two ends.
#[derive(Clone, Debug)]
struct Capability {
    /// A UUID, which is safe in a path.
    session: String,
    token: Secret,
    ends: SystemTime,
}

impl Capability {
    fn token(&self, lifetime: Lifetime, now: SystemTime) -> Result<&Secret, Failure> {
        if now < self.ends {
            Ok(&self.token)
        } else {
            Err(Failure::Capability(lifetime, Lapse::Expired))
        }
    }
}

/// Allows status changes and downloads until `attemptDeadlineAt`, or until every platform is
/// ready, failed or cancelled.
#[derive(Clone, Debug)]
pub struct Preparation(Capability);

/// Allows changing the release link and confirming posts for 24 hours. The server uses the same
/// token as for [`Preparation`], but that one ends much earlier.
#[derive(Clone, Debug)]
pub struct Publishing(Capability);

impl Preparation {
    pub fn token(&self, now: SystemTime) -> Result<&Secret, Failure> {
        self.0.token(Lifetime::Preparation, now)
    }
}

impl Publishing {
    pub fn token(&self, now: SystemTime) -> Result<&Secret, Failure> {
        self.0.token(Lifetime::Publishing, now)
    }

    /// The first part of the addresses that this allows.
    pub fn path(&self) -> String {
        format!("/social-prep/{}", self.0.session)
    }

    /// Whether an answer is about this session.
    pub fn is_session(&self, session: &str) -> bool {
        self.0.session == session
    }

    #[cfg(test)]
    pub fn ends(&self) -> SystemTime {
        self.0.ends
    }

    #[cfg(test)]
    pub fn expire(&mut self) {
        self.0.ends = SystemTime::UNIX_EPOCH;
    }
}

/// Why a [`Publishing`] request didn't get what it asked for.
#[derive(Debug, PartialEq)]
pub enum NoResult {
    /// The token no longer works, so only a new link helps.
    Lapsed(Lapse),
    /// The server knows the request, but refuses it.
    Refused(Refusal),
    /// Companion refused to send it, so the server knows nothing of it.
    NotSent(Failure),
    /// Something answered, but not as the server's contract says. Older servers do that, and
    /// proxies.
    Unsupported,
    /// There was no answer. The server may still have done what was asked.
    NoAnswer,
}

/// The `error` of an answer, with its status.
#[derive(Debug, PartialEq)]
pub struct Refusal {
    status: u16,
    error: Value,
}

impl Refusal {
    /// The server sends each code with one status. Another one comes from something in between.
    pub fn is(&self, status: u16, code: &str) -> bool {
        self.status == status && self.code() == code
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.error.get(name)
    }

    fn code(&self) -> &str {
        self.error["code"].as_str().unwrap_or_default()
    }
}

/// A file of the post, as CreatorCrate described it when the link was created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub id: u64,
    pub role: Role,
    pub name: String,
    /// With its dot.
    pub extension: String,
    pub mime_type: String,
    pub size: u64,
    /// Below the folder of the project.
    pub relative_path: String,
    /// Where the file is on the computer that CreatorCrate's Open locally settings describe.
    pub windows_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Primary,
    Preview,
    Attachment,
}

/// What to post on one platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub platform: Platform,
    pub title: String,
    pub body: String,
    pub assets: Vec<Asset>,
}

#[derive(Debug)]
pub struct Redeemed {
    pub release: u32,
    /// In the order of the server, and at least one.
    pub contents: Vec<Content>,
    pub preparation: Preparation,
    pub publishing: Publishing,
}

/// The server and the right to talk to it.
#[derive(Clone)]
pub struct Client {
    server: Server,
    trust: Arc<TrustStore>,
}

impl Client {
    pub fn new(server: Server, trust: Arc<TrustStore>) -> Self {
        Self { server, trust }
    }

    pub fn origin(&self) -> &InstallOrigin {
        self.server.origin()
    }

    pub fn trust(&self) -> &TrustStore {
        &self.trust
    }

    /// Every request goes through here. The user can withdraw the trust at any time.
    fn send(&self, call: &Call<'_>, cancellation: &Cancellation) -> Result<Answer, Failure> {
        cancellation.check()?;
        if !self.trust.trusts_server(self.origin()) {
            return Err(Failure::ServerNotTrusted);
        }
        self.server.send(call, cancellation)
    }

    /// Exchanges the intent for the content. This works once.
    pub fn redeem(&self, intent: &Secret, cancellation: &Cancellation) -> Result<Redeemed, Failure> {
        let body = serde_json::json!({ "intent": intent.expose() }).to_string();
        let call = Call {
            method: Method::Post,
            path: "/social-prep/redeem",
            bearer: None,
            json: Some(&body),
            limit: REQUEST_TIMEOUT,
        };
        let asked = SystemTime::now();
        let answer = self.send(&call, cancellation)?;
        if answer.status() == 401 {
            return Err(Failure::InvalidIntent);
        }
        if !answer.is_success() {
            return Err(Failure::Unreachable);
        }
        // The clocks of the server and this computer may differ.
        let server_time = answer.field("date").and_then(http_date);
        let body = answer.read(MAX_CONTENT).map_err(failure)?;
        let contents: ContentAnswer = parse(&body)?;
        contents.check(asked, server_time.unwrap_or(asked)).ok_or(Failure::InvalidAnswer)
    }

    /// Tells the server that `platform` has reached `status`. If the connection ends before the
    /// answer, this finds out whether the server got it.
    pub fn set_status(
        &self,
        preparation: &Preparation,
        platform: Platform,
        status: Status,
        detail: Option<&'static str>,
        limit: Duration,
        cancellation: &Cancellation,
    ) -> Result<(), Failure> {
        let result = self.patch(preparation, platform, status, detail, limit, cancellation);
        if result != Err(Failure::Unreachable) {
            return result;
        }
        match self.statuses(preparation, limit, cancellation) {
            Ok(statuses) if statuses.contains(&(platform, status)) => Ok(()),
            // The last platform ends the session. Only this Companion could do that.
            Err(Failure::Capability(_, Lapse::Finished)) if status != Status::Staging => Ok(()),
            _ => result,
        }
    }

    fn patch(
        &self,
        preparation: &Preparation,
        platform: Platform,
        status: Status,
        detail: Option<&'static str>,
        limit: Duration,
        cancellation: &Cancellation,
    ) -> Result<(), Failure> {
        let session = &preparation.0.session;
        let body = serde_json::json!({ "status": status, "detailCode": detail, "message": null });
        let call = Call {
            method: Method::Patch,
            path: &format!("/social-prep/{session}/platforms/{}", platform.name()),
            bearer: Some(preparation.token(SystemTime::now())?),
            json: Some(&body.to_string()),
            limit,
        };
        let updated: PlatformAnswer = self.json(&call, cancellation)?;
        let confirmed = updated.ok
            && updated.session_id == *session
            && updated.platform.platform == platform
            && updated.platform.status == status;
        if confirmed { Ok(()) } else { Err(Failure::InvalidAnswer) }
    }

    /// The platforms that still belong to the session.
    pub fn statuses(
        &self,
        preparation: &Preparation,
        limit: Duration,
        cancellation: &Cancellation,
    ) -> Result<Vec<(Platform, Status)>, Failure> {
        let session = &preparation.0.session;
        let call = Call {
            method: Method::Get,
            path: &format!("/social-prep/{session}/status"),
            bearer: Some(preparation.token(SystemTime::now())?),
            json: None,
            limit,
        };
        let answer: StatusAnswer = self.json(&call, cancellation)?;
        if !answer.ok || answer.session_id != *session || answer.state != "redeemed" {
            return Err(Failure::InvalidAnswer);
        }
        Ok(answer.platforms.iter().map(|it| (it.platform, it.status)).collect())
    }

    fn json<T: DeserializeOwned>(
        &self,
        call: &Call<'_>,
        cancellation: &Cancellation,
    ) -> Result<T, Failure> {
        let answer = self.send(call, cancellation)?;
        if !answer.is_success() {
            return Err(refusal(answer));
        }
        parse(&answer.read(MAX_JSON).map_err(failure)?)
    }

    /// Sends a request that `publishing` allows, to the address below its session. `accept`
    /// checks the answer and takes from it what matters.
    ///
    /// Never sends anything twice. Unless this returns [`NoResult::NotSent`],
    /// [`NoResult::Lapsed`] or a refusal that the caller knows, the server may have done it.
    pub fn publish<T: DeserializeOwned, R>(
        &self,
        publishing: &Publishing,
        method: Method,
        end: &str,
        json: Option<&str>,
        accept: impl FnOnce(T) -> Option<R>,
        cancellation: &Cancellation,
    ) -> Result<R, NoResult> {
        let no_result = |failure| match failure {
            Failure::Capability(_, lapse) => NoResult::Lapsed(lapse),
            Failure::ServerNotTrusted | Failure::InsecureServer | Failure::Certificate => {
                NoResult::NotSent(failure)
            }
            Failure::RedirectRefused => NoResult::Unsupported,
            _ => NoResult::NoAnswer,
        };
        let call = Call {
            method,
            path: &format!("{}/{end}", publishing.path()),
            bearer: Some(publishing.token(SystemTime::now()).map_err(no_result)?),
            json,
            limit: REQUEST_TIMEOUT,
        };
        let answer = self.send(&call, cancellation).map_err(no_result)?;
        let (status, success) = (answer.status(), answer.is_success());
        if status >= 500 {
            return Err(NoResult::NoAnswer);
        }
        let body = match answer.read(MAX_PUBLISHING) {
            Ok(body) => body,
            Err(BodyError::TooLarge) => return Err(NoResult::Unsupported),
            Err(BodyError::Failed(failure)) => return Err(no_result(failure)),
        };
        if success {
            let accepted = serde_json::from_slice(&body).ok().and_then(accept);
            return accepted.ok_or(NoResult::Unsupported);
        }
        let Ok(RefusalAnswer { ok: false, error }) = serde_json::from_slice(&body) else {
            return Err(NoResult::Unsupported);
        };
        let refusal = Refusal { status, error };
        match Failure::from_server(refusal.code()) {
            Failure::Capability(_, lapse) if matches!(status, 401 | 403 | 409) => {
                Err(NoResult::Lapsed(lapse))
            }
            _ => Err(NoResult::Refused(refusal)),
        }
    }

    /// Downloads a file and passes it on piece by piece. It has to have exactly the size that
    /// was announced with the content.
    pub fn download(
        &self,
        preparation: &Preparation,
        asset: &Asset,
        write: impl FnMut(&[u8]) -> Result<(), Failure>,
        cancellation: &Cancellation,
    ) -> Result<(), Failure> {
        if asset.size > MAX_FILE {
            return Err(Failure::Media(MediaFailure::FileTooLarge));
        }
        let call = Call {
            method: Method::Get,
            path: &format!("/social-prep/{}/assets/{}", preparation.0.session, asset.id),
            bearer: Some(preparation.token(SystemTime::now())?),
            json: None,
            limit: REQUEST_TIMEOUT,
        };
        let incomplete = |failure| match failure {
            Failure::Unreachable | Failure::InvalidAnswer => {
                Failure::Media(MediaFailure::DownloadFailed)
            }
            failure => failure,
        };
        let answer = self.send(&call, cancellation).map_err(incomplete)?;
        if !answer.is_success() {
            return Err(incomplete(refusal(answer)));
        }
        if answer.length().is_some_and(|length| length != asset.size) {
            return Err(Failure::Media(MediaFailure::SizeMismatch));
        }
        match answer.stream(asset.size, write) {
            Ok(size) if size == asset.size => Ok(()),
            Ok(_) | Err(BodyError::TooLarge) => Err(Failure::Media(MediaFailure::SizeMismatch)),
            Err(BodyError::Failed(failure)) => Err(incomplete(failure)),
        }
    }
}

fn failure(error: BodyError) -> Failure {
    match error {
        BodyError::TooLarge => Failure::AnswerTooLarge,
        BodyError::Failed(failure) => failure,
    }
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body).map_err(|_| Failure::InvalidAnswer)
}

/// Why the server refused a request. Something in between, such as a proxy, may have answered
/// in its place.
fn refusal(answer: Answer) -> Failure {
    #[derive(Deserialize)]
    struct Refusal {
        error: Reason,
    }
    #[derive(Deserialize)]
    struct Reason {
        code: String,
    }
    match answer.read(MAX_JSON) {
        Ok(body) => match serde_json::from_slice::<Refusal>(&body) {
            Ok(refusal) => Failure::from_server(&refusal.error.code),
            Err(_) => Failure::Unreachable,
        },
        Err(BodyError::Failed(failure @ Failure::Cancelled)) => failure,
        Err(_) => Failure::Unreachable,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusalAnswer {
    ok: bool,
    error: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlatformAnswer {
    ok: bool,
    session_id: String,
    platform: PlatformRow,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StatusAnswer {
    ok: bool,
    session_id: String,
    state: String,
    #[serde(rename = "attemptDeadlineAt")]
    _deadline: String,
    platforms: Vec<PlatformRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlatformRow {
    platform: Platform,
    status: Status,
    #[serde(rename = "detailCode")]
    _detail_code: Option<String>,
    #[serde(rename = "attempts")]
    _attempts: u32,
    #[serde(rename = "preparedAt")]
    _prepared_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContentAnswer {
    ok: bool,
    session_id: String,
    release_id: u32,
    attempt_deadline_at: String,
    platforms: Vec<ContentRow>,
    media_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentRow {
    platform: Platform,
    title: String,
    body: String,
    assets: Vec<AssetRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssetRow {
    asset_id: u64,
    role: Role,
    #[serde(rename = "sortOrder")]
    _sort_order: u64,
    filename: String,
    extension: String,
    mime_type: String,
    size_bytes: u64,
    relative_path: String,
    is_present: u8,
    #[serde(default)]
    windows_path: Option<String>,
}

impl ContentAnswer {
    /// The rules of the older helper's `SocialRedeemClient.cs`.
    fn check(self, asked: SystemTime, server_time: SystemTime) -> Option<Redeemed> {
        let release = i32::try_from(self.release_id).is_ok_and(|id| id > 0);
        if !self.ok || !release || !is_uuid(&self.session_id) || self.platforms.is_empty() {
            return None;
        }
        let token = Secret::parse(&self.media_token)?;
        let left = server_date(&self.attempt_deadline_at)?
            .duration_since(server_time)
            .unwrap_or_default();
        let mut platforms = Vec::new();
        let mut contents = Vec::new();
        for row in self.platforms {
            if platforms.contains(&row.platform) || row.title.is_empty() {
                return None;
            }
            platforms.push(row.platform);
            let mut known = HashSet::new();
            let assets: Option<Vec<_>> = row.assets.into_iter().map(AssetRow::check).collect();
            let assets = assets.filter(|assets| assets.iter().all(|it| known.insert(it.id)))?;
            contents.push(Content {
                platform: row.platform,
                title: row.title,
                body: row.body,
                assets,
            });
        }
        let capability = |ends| Capability {
            session: self.session_id.clone(),
            token: token.clone(),
            ends,
        };
        Some(Redeemed {
            release: self.release_id,
            contents,
            preparation: Preparation(capability(asked + left)),
            publishing: Publishing(capability(asked + PUBLISHING_TIME)),
        })
    }
}

impl AssetRow {
    fn check(self) -> Option<Asset> {
        let letters = self.extension.strip_prefix('.').unwrap_or(&self.extension);
        let extension = (1..=16).contains(&letters.len())
            && letters.bytes().all(|it| it.is_ascii_alphanumeric());
        let suffix = format!(".{letters}");
        // Lowercase changes the length of some characters, but not of the extension.
        let named = self.filename.to_lowercase().ends_with(&suffix.to_lowercase());
        let valid = extension
            && named
            && i64::try_from(self.asset_id).is_ok_and(|id| id > 0)
            && i64::try_from(self.size_bytes).is_ok()
            && self.mime_type.contains('/')
            && !self.relative_path.is_empty()
            && self.is_present <= 1;
        valid.then_some(Asset {
            id: self.asset_id,
            role: self.role,
            name: self.filename,
            extension: suffix,
            mime_type: self.mime_type,
            size: self.size_bytes,
            relative_path: self.relative_path,
            windows_path: self.windows_path,
        })
    }
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `2026-12-24 15:24:53`, in UTC.
pub fn server_date(value: &str) -> Option<SystemTime> {
    let (date, time) = value.split_once(' ')?;
    let mut date = date.split('-');
    let (year, month, day) = (date.next()?, date.next()?, date.next()?);
    if date.next().is_some() || (year.len(), month.len(), day.len()) != (4, 2, 2) {
        return None;
    }
    moment(number(year)?, number(month)?, number(day)?, time)
}

/// `Thu, 24 Dec 2026 15:24:53 GMT`
fn http_date(value: &str) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<_> = value.split(' ').collect();
    let [_, day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|it| it == month)? as u64 + 1;
    moment(number(year)?, month, number(day)?, time)
}

fn number(value: &str) -> Option<u64> {
    value.bytes().all(|it| it.is_ascii_digit()).then(|| value.parse().ok())?
}

fn moment(year: u64, month: u64, day: u64, time: &str) -> Option<SystemTime> {
    let mut time = time.split(':').map(|part| number(part).filter(|_| part.len() == 2));
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    let valid = (1970..=9999).contains(&year)
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60
        && time.next().is_none();
    if !valid {
        return None;
    }
    // Counts from March, so that the leap day is the last of its year.
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day - 1;
    let seconds = (days - 719_468) * 86_400 + hour * 3600 + minute * 60 + second;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests;

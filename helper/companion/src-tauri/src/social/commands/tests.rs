use std::fs;
use std::path::Path;

use super::*;
use crate::guard::{MAIN, SETUP};
use crate::social::drag::InvalidSelection;
use crate::social::mock_server::{CreatorCrate, asset};
use crate::social::preview::tests::size_of;
use crate::social::views::tests::{json_of, post, setup};
use crate::social::window::check_files;

const LABEL: &str = "social-0123456789abcdef0123456789abcdef";

fn page() -> Url {
    let origin = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
    format!("{origin}/social-poster.html").parse().unwrap()
}

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn commands_need_the_window_of_a_session_and_its_page() {
    let page = page();
    let session = authorize(LABEL, Some(&page)).unwrap();
    assert_eq!(session.window_label(), LABEL, "the window decides about the session");
    for label in [MAIN, SETUP, "settings", "social-proof", "social-*", "social-", &LABEL[7..], ""] {
        assert_eq!(authorize(label, Some(&page)), Err(SocialError::Unauthorized), "{label}");
    }
    let remote = "https://cc.example/social-poster.html".parse().unwrap();
    let other = page.join("index.html").unwrap();
    let blank = "about:blank".parse().unwrap();
    for url in [Some(&remote), Some(&other), Some(&blank), None] {
        assert_eq!(authorize(LABEL, url), Err(SocialError::Unauthorized));
    }
}

/// A page can only choose between what Companion has offered. It can't name a folder.
#[test]
fn a_decision_is_one_of_four_words() {
    use serde_json::{Value, from_value, json};

    let decision = |value: Value| from_value::<Decision>(value).ok();
    for (word, expected) in [
        ("allow_server", Decision::AllowServer),
        ("allow_parent", Decision::AllowParent),
        ("allow_project", Decision::AllowProject),
        ("decline", Decision::Decline),
    ] {
        assert_eq!(decision(json!(word)), Some(expected));
    }
    for other in [
        json!(true),
        json!(null),
        json!(0),
        json!(""),
        json!("allow"),
        json!("AllowParent"),
        json!(r"C:\Users"),
        json!("/home"),
        json!({ "allow_parent": r"C:\Users" }),
        json!(["allow_parent", r"C:\Users"]),
    ] {
        assert_eq!(decision(other.clone()), None, "{other}");
    }
}

#[test]
fn only_identifiers_of_the_platform_select_files() {
    let setup = setup("commands-select");
    let (cc, original) = post(&setup.dir);
    let session = setup.publish(&cc);
    let ready = setup.views.ready_post(&session).unwrap();
    let select = |platform, values: &[&str]| ready.select(platform, &ids(values));

    // The order is that of the release, not that of the page.
    assert_eq!(select(Platform::Patreon, &["1", "2", "1"]), Ok(vec![2, 1]));
    assert_eq!(select(Platform::Patreon, &[]), Ok(vec![]));
    // The first asset isn't part of the post on Bluesky, and there is none on X.
    assert_eq!(select(Platform::Bluesky, &["2"]), Ok(vec![2]));
    assert_eq!(select(Platform::Bluesky, &["2", "1"]), Err(Unknown));
    assert_eq!(select(Platform::X, &[]), Err(Unknown));
    for id in [
        "",
        "3",
        "01",
        "+1",
        " 1",
        "1.0",
        "-1",
        "a.png",
        "final/a.png",
        "../1",
        "/etc/passwd",
        r"C:\Windows\win.ini",
        "file:///etc/passwd",
        original.to_str().unwrap(),
    ] {
        assert_eq!(select(Platform::Patreon, &["1", id]), Err(Unknown), "{id}");
        assert_eq!(ready.asset(id).err(), Some(Unknown), "{id}");
    }
}

#[test]
fn a_window_cannot_reach_the_session_of_another() {
    let setup = setup("commands-isolation");
    let (cc, _) = post(&setup.dir);
    let first = setup.publish(&cc);
    let other = asset(7, "z.png", 5, None);
    let second = CreatorCrate::new(&[("x", vec![other])], &[(7, b"other")]);
    let second = setup.publish(&second);
    assert_ne!(first, second);

    let of = |session: &SessionId| setup.views.ready_post(session).unwrap();
    assert_eq!(of(&first).select(Platform::X, &ids(&["7"])), Err(Unknown));
    assert_eq!(of(&second).select(Platform::X, &ids(&["1"])), Err(Unknown));
    assert_eq!(of(&second).text(Platform::Patreon, Field::Body), Err(Unknown));
    assert_eq!(preview_of(&setup.views, &second, "1"), Err(SocialError::Unknown));
    assert!(preview_of(&setup.views, &first, "1").is_ok());
    assert_ne!(downloads_of(&setup.views, &first), downloads_of(&setup.views, &second));
    assert!(!json_of(&setup.views, &second).to_string().contains("a.png"));

    // A window whose session is over can do nothing, not even with its own identifiers.
    setup.views.closed(&first);
    assert!(setup.views.snapshot(&first).is_err());
    assert_eq!(preview_of(&setup.views, &first, "1"), Err(SocialError::Unknown));
    assert_eq!(downloads_of(&setup.views, &first), Err(SocialError::Unknown));
    assert!(check_files(&setup.views, &first, &[2]).is_err());
    assert!(setup.views.report(&first).is_err());
    assert!(of(&second).files(&[7]).is_ok());
}

#[test]
fn the_texts_for_the_clipboard_are_those_of_the_server() {
    let setup = setup("commands-texts");
    let cc = CreatorCrate::new(&[("patreon", vec![]), ("x", vec![]), ("bluesky", vec![])], &[]);
    let title = "  Tïtle 猫\u{301} ";
    let bodies = ["\r\n a\nb\r\nc\r🎨👨‍👩‍👧 \t\r\n\n", "", "e\u{301} é עברית‏ \u{a0}"];
    cc.change_content(|content| {
        for (index, body) in bodies.iter().enumerate() {
            content["platforms"][index]["title"] = title.into();
            content["platforms"][index]["body"] = (*body).into();
        }
    });
    let session = setup.publish(&cc);
    let ready = setup.views.post(&session).unwrap();
    assert_eq!(ready.text(Platform::Patreon, Field::Title), Ok(title));
    for (platform, body) in [Platform::Patreon, Platform::X, Platform::Bluesky].into_iter().zip(bodies) {
        assert_eq!(ready.text(platform, Field::Body), Ok(body));
    }
    for platform in [Platform::X, Platform::Bluesky] {
        assert_eq!(ready.text(platform, Field::Title), Err(Unknown), "it isn't shown there");
    }
}

#[test]
fn previews_need_a_usable_picture_and_say_nothing_about_the_file() {
    let setup = setup("commands-previews");
    let (folder, named) = crate::social::media::tests::project(&setup.dir, "Pictures");
    let at = |name: &str| Some(format!(r"{named}\final\{name}"));
    let picture = crate::social::preview::tests::png(400, 200);
    fs::write(folder.join("final/good.png"), &picture).unwrap();
    fs::write(folder.join("final/broken.png"), "not a picture").unwrap();
    let mut film = asset(3, "film.mp4", 4, None);
    film["extension"] = "mp4".into();
    film["mimeType"] = "video/mp4".into();
    let assets = vec![
        asset(1, "good.png", picture.len(), at("good.png")),
        asset(2, "broken.png", 13, at("broken.png")),
        film,
    ];
    let cc = CreatorCrate::new(&[("x", assets)], &[(3, b"film")]);
    let session = setup.publish(&cc);
    let requests = cc.log().len();
    let staged = downloads_of(&setup.views, &session).unwrap();
    let used = |folder: &Path| {
        fs::metadata(folder.join(".companion-social-staging")).unwrap().modified().unwrap()
    };
    let before = used(&staged);

    let preview = |id: &str| preview_of(&setup.views, &session, id);
    assert_eq!(size_of(&preview("1").unwrap()), (192, 96));
    for id in ["2", "3"] {
        assert_eq!(preview(id), Err(SocialError::NoPreview));
        let view = json_of(&setup.views, &session);
        let shown = view["platforms"][0]["assets"].as_array().unwrap();
        let shown = shown.iter().find(|it| it["id"] == id).unwrap();
        assert!(shown["problem"].is_null(), "{shown}");
    }
    assert!(check_files(&setup.views, &session, &[1, 2, 3]).is_ok());
    fs::remove_file(folder.join("final/good.png")).unwrap();
    assert_eq!(preview("1"), Err(SocialError::FileUnavailable));
    fs::remove_file(staged.join("3").join("film.mp4")).unwrap();
    assert_eq!(preview("3"), Err(SocialError::NoPreview));
    assert_eq!(cc.log().len(), requests, "nothing is downloaded for a preview");
    assert_eq!(used(&staged), before, "downloads aren't kept longer because of it");
}

#[test]
fn one_missing_file_stops_the_whole_drag_and_is_explained() {
    let setup = setup("commands-drag");
    let (cc, original) = post(&setup.dir);
    let session = setup.publish(&cc);
    let requests = cc.log().len();
    let check = |assets: &[u64]| check_files(&setup.views, &session, assets).map(drop);
    assert_eq!(check(&[2, 1]), Ok(()));
    assert_eq!(check(&[]), Err(InvalidSelection::Empty));

    let content = fs::read(&original).unwrap();
    fs::remove_file(&original).unwrap();
    let error = check(&[2, 1]).unwrap_err().to_string();
    for part in ["Nothing was dragged", "“a.png” is no longer where it was", "prepare the post again in CreatorCrate"] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!error.contains("Item"), "the user sees the name, not the path: {error}");
    assert_eq!(check(&[2]), Ok(()), "the others can still be dragged");
    fs::write(&original, content).unwrap();
    assert_eq!(check(&[2, 1]), Ok(()));

    let staged = downloads_of(&setup.views, &session).unwrap();
    fs::remove_file(staged.join("2").join("b 猫.txt")).unwrap();
    let error = check(&[2, 1]).unwrap_err().to_string();
    assert!(error.contains("“b 猫.txt” is no longer among Companion’s downloads"), "{error}");
    assert_eq!(cc.log().len(), requests, "the server is not even asked");

    let (_, folders) = setup.trust.list().unwrap();
    setup.trust.remove_folder(&folders[0]).unwrap();
    assert!(check(&[1]).unwrap_err().to_string().contains("no longer allow"));
}

#[test]
fn only_the_own_downloads_of_a_session_can_be_opened() {
    let setup = setup("commands-downloads");
    let (cc, original) = post(&setup.dir);
    let session = setup.publish(&cc);
    let folder = downloads_of(&setup.views, &session).unwrap();
    assert_eq!(folder, setup.dir.paths().social_staging().join(session.as_str()));

    // Without its marker the directory isn't Companion's.
    let marker = folder.join(".companion-social-staging");
    let text = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    assert_eq!(downloads_of(&setup.views, &session), Err(SocialError::NoDownloads));
    fs::write(&marker, text).unwrap();
    assert!(downloads_of(&setup.views, &session).is_ok());

    // All files of this one are the user's.
    let content = fs::read(&original).unwrap();
    let named = crate::social::media::tests::project(&setup.dir, "Item").1;
    let local = asset(1, "a.png", content.len(), Some(format!(r"{named}\final\a.png")));
    let cc = CreatorCrate::new(&[("x", vec![local])], &[]);
    let session = setup.publish(&cc);
    assert_eq!(json_of(&setup.views, &session)["hasDownloads"], false);
    assert_eq!(downloads_of(&setup.views, &session), Err(SocialError::NoDownloads));
}

#[test]
fn errors_have_a_code_and_a_text() {
    let error = serde_json::to_value(SocialError::Clipboard(ClipboardError::Busy)).unwrap();
    let message = "Another app is using the clipboard. Try again.";
    assert_eq!(error, serde_json::json!({ "code": "clipboard", "message": message }));
}

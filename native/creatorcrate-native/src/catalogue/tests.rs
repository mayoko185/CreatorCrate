use serde_json::json;

use super::*;

fn asked(kind: &str, request: Value) -> Result<Asked, Refusal> {
    read(kind, request.as_object().unwrap(), DeletedPages::AsNamed)
}

fn refused(kind: &str, request: Value) -> String {
    match asked(kind, request) {
        Ok(_) => panic!("accepted"),
        Err((code, message)) => {
            assert_eq!(code, "malformed_message");
            message
        }
    }
}

#[test]
fn every_read_is_accepted_with_its_subject_and_only_its_own_members() {
    let project = json!("project:7");
    let reads = [
        ("catalogue_projects", "list", None, json!({ "statuses": ["tbd"], "limit": 25, "summaries": true })),
        ("catalogue_projects", "dashboard", None, json!({ "limit": 8, "also": [1, 2] })),
        ("catalogue_projects", "project", Some(&project), json!({})),
        ("catalogue_projects", "workspace", Some(&project), json!({})),
        ("catalogue_projects", "categories", Some(&project), json!({ "category": 4 })),
        ("catalogue_projects", "primary_image", Some(&project), json!({})),
        ("catalogue_projects", "options", None, json!({ "selected": [3] })),
        ("catalogue_projects", "calendar_options", None, json!({})),
        ("catalogue_assets", "context", Some(&project), json!({ "extensions": ["png"] })),
        ("catalogue_assets", "page", Some(&project), json!({ "category": 4, "sort": "category", "page_size": 25, "slideshow": true })),
        ("catalogue_assets", "asset", Some(&project), json!({ "asset": 9, "category": "uncategorized" })),
        ("catalogue_assets", "category", Some(&project), json!({ "category": 4, "order": "desc" })),
        ("catalogue_assets", "ids", Some(&project), json!({})),
        ("catalogue_assets", "named", None, json!({ "assets": [9, 10] })),
        ("catalogue_assets", "processing_scope", Some(&project), json!({ "assets": [9], "directories": [["Final", true], ["", false]] })),
        ("catalogue_assets", "processing_destinations", Some(&project), json!({ "paths": ["Final/a.png"], "assets": [9] })),
        ("catalogue_assets", "asset_presence", Some(&project), json!({ "asset": 9 })),
        ("catalogue_library", "context", None, json!({ "projects": [], "types": ["images"] })),
        ("catalogue_library", "extensions", None, json!({ "include_archived": true })),
        ("catalogue_library", "page", None, json!({ "sort": "project", "categories": ["art"], "page_size": null })),
        ("catalogue_release", "assets", Some(&json!("release:3")), json!({ "selection": "all", "described": [5] })),
        ("catalogue_picker", "projects", None, json!({ "limit": 21, "after_text": "a", "after_id": 1 })),
        ("catalogue_picker", "assets", Some(&project), json!({ "limit": 21, "query": "x" })),
        ("catalogue_settings", "application", None, json!({})),
        ("catalogue_settings", "application", Some(&project), json!({})),
        ("catalogue_settings", "image_rebuild", None, json!({})),
        ("catalogue_processing", "presets", None, json!({ "operation_type": "convert" })),
        ("catalogue_processing", "preset", Some(&json!("preset:3")), json!({})),
        ("catalogue_processing", "created_presets", None, json!({ "operations": ["a".repeat(32)] })),
        ("catalogue_processing", "scale_maps", None, json!({ "canonical": true })),
        ("catalogue_processing", "watermarks", None, json!({})),
        ("catalogue_processing", "watermark", Some(&json!("watermark:3")), json!({})),
        ("catalogue_processing", "default_watermark", None, json!({})),
        ("catalogue_books", "books", None, json!({ "chapters": true })),
        ("catalogue_books", "book", Some(&json!("book:3")), json!({ "chapters": true })),
        ("catalogue_books", "chapter", Some(&json!("chapter:3")), json!({})),
        ("catalogue_books", "contents", Some(&json!("book:3")), json!({})),
        ("catalogue_books", "page_texts", Some(&json!("book:3")), json!({ "pages": [4, 5] })),
        ("catalogue_books", "covers", None, json!({ "books": [3, 4] })),
        ("catalogue_books", "covered", Some(&json!("asset:3")), json!({})),
        ("catalogue_books", "previews", Some(&json!("book:3")), json!({})),
        ("catalogue_book_export", "books", None, json!({ "books": [3, 4] })),
        ("catalogue_releases", "list", None, json!({ "today": "2026-05-01", "schedule": "overdue", "asset": 3, "page_size": 25 })),
        ("catalogue_releases", "release", Some(&json!("release:3")), json!({ "complete": true })),
        ("catalogue_releases", "project", Some(&project), json!({ "active": 10, "recent": 5 })),
        ("catalogue_releases", "recent", None, json!({ "projects": [3] })),
        ("catalogue_releases", "targets", Some(&project), json!({})),
        ("catalogue_releases", "assets", None, json!({ "assets": [3] })),
        ("catalogue_releases", "calendar", None, json!({ "from": "2026-12-01", "until": "2027-01-01", "projects": [3], "types": ["images"] })),
        (
            "catalogue_releases",
            "dashboard",
            None,
            json!({
                "today": "2026-05-01", "week_end": "2026-05-08", "tomorrow": "2026-05-02", "strip_from": "2026-04-27", "strip_until": "2026-05-11",
                "later": 5, "undated": 10, "published": 4, "open_days": 3, "projects": 8, "retained": [1],
            }),
        ),
    ];
    for (kind, name, subject, query) in reads {
        let mut request = json!({ "read": name, "query": query });
        if let Some(subject) = subject {
            request["subject"] = subject.clone();
        }
        let asked = asked(kind, request.clone()).unwrap_or_else(|(_, message)| panic!("{name}: {message}"));
        assert_eq!(matches!(asked, Asked::Small(_)), name == "asset_presence", "{name}");

        let mut unknown = request.clone();
        unknown["query"]["sql"] = json!("SELECT 1");
        assert!(refused(kind, unknown).contains("unknown member"), "{name}");
        // The subject of another kind, or one where none belongs.
        request["subject"] = json!(if kind.starts_with("catalogue_release") { "tag:3" } else { "release:3" });
        assert!(refused(kind, request).contains("\"subject\""), "{name}");
    }
}

#[test]
fn malformed_requests_are_refused_before_anything_is_reserved() {
    for subject in ["project:0", "project:07", "project:-1", "project:", "7", "project:9007199254740992"] {
        refused("catalogue_assets", json!({ "read": "ids", "subject": subject }));
    }
    for query in [
        json!({ "page_size": 0 }),
        json!({ "page_size": 1001 }),
        json!({ "page_size": "all" }),
        json!({ "page": 0 }),
        json!({ "sort": "project" }),
        json!({ "sort": "a.id; DROP TABLE assets" }),
        json!({ "order": "ASC" }),
        json!({ "tags": [0] }),
        json!({ "tags": ["1"] }),
        json!({ "extensions": "png" }),
        json!({ "category": "all" }),
        json!({ "slideshow": 1 }),
        json!([]),
    ] {
        refused("catalogue_assets", json!({ "read": "page", "subject": "project:1", "query": query }));
    }
    refused("catalogue_picker", json!({ "read": "projects", "query": { "limit": 5, "after_id": 3 } }));
    refused("catalogue_picker", json!({ "read": "projects", "query": { "limit": 0 } }));
    for books in [json!([]), json!(null), json!([0]), json!(vec![1; 257])] {
        refused("catalogue_book_export", json!({ "read": "books", "query": { "books": books } }));
    }
    refused("catalogue_book_export", json!({ "read": "books", "subject": "book:1", "query": { "books": [1] } }));
    refused("catalogue_projects", json!({ "read": "page" }));
    refused("catalogue_projects", json!({ "query": {} }));
}

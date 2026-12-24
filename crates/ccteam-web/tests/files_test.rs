use std::net::SocketAddr;

use ccteam_core::{CcteamPaths, ProjectState};
use ccteam_web::{router_with_state, AppState, AuthState};
use serde_json::{json, Value};
use tempfile::TempDir;

const TOKEN: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

#[tokio::test]
async fn markdown_preview_renders_documents_and_links_without_executing_html() {
    let (_tmp, paths, addr, client) = fixture().await;
    std::fs::write(paths.project_dir("demo").join("web/README.md"), "# Markdown document\n\n| Name | Value |\n| --- | --- |\n| hello | world |\n\n- [x] finished\n\n```rust\nfn main() {}\n```\n\n![dot](assets/dot.svg)\n\n[Next](next.markdown)\n\n<script>parent.document.body.textContent='unsafe'</script>\n\n[bad](javascript:alert(1))").unwrap();
    std::fs::write(
        paths.project_dir("demo").join("web/next.markdown"),
        "# Next document",
    )
    .unwrap();
    let response = client
        .post(format!("http://{addr}/api/v1/projects/demo/files/preview"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .json(&json!({"path":"web/README.md"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        200,
        "Markdown must share the preview flow"
    );
    let link: Value = response.json().await.unwrap();
    let url = link["url"].as_str().unwrap();
    let response = client
        .get(format!("http://{addr}{url}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    assert!(!response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("allow-scripts"));
    let html = response.text().await.unwrap();
    assert!(html.contains("<h1") && html.contains("Markdown document"));
    assert!(html.contains("<table>") && html.contains("type=\"checkbox\""));
    assert!(html.contains("language-rust") && html.contains("assets/dot.svg"));
    assert!(!html.contains("<script>") && !html.contains("href=\"javascript:"));
    let next = client
        .get(format!(
            "http://{addr}{}",
            url.replace("README.md", "next.markdown")
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(next.status(), 200);
    assert!(next.text().await.unwrap().contains("Next document"));
}

#[tokio::test]
async fn ownership_changes_revoke_previews_and_remote_projects_never_read_local_files() {
    use ccteam_core::{
        config::{self, CcteamConfig, ProjectEntry},
        tenants::TenantRegistry,
    };
    let (_tmp, paths, addr, client) = fixture().await;
    let mut registry = TenantRegistry::default();
    let alice = registry.add("alice");
    let alice_token = alice.web_token.clone();
    registry.save(&paths.users_dir()).unwrap();
    let root = format!("http://{addr}/api/v1/projects/demo");
    assert_eq!(
        client
            .get(format!("{root}/files"))
            .bearer_auth(format!("ccteam:{alice_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let mut state = ProjectState::load(&paths.project_state("demo")).unwrap();
    state.owner = Some(format!("user:{}", alice.id));
    state.save(&paths.project_state("demo")).unwrap();
    let preview: Value = client
        .post(format!("{root}/files/preview"))
        .bearer_auth(format!("ccteam:{alice_token}"))
        .json(&json!({"path":"web/index.html"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = format!("http://{addr}{}", preview["url"].as_str().unwrap());
    assert_eq!(client.get(&url).send().await.unwrap().status(), 200);
    state.owner = Some("user:web-api".into());
    state.save(&paths.project_state("demo")).unwrap();
    assert_eq!(client.get(url).send().await.unwrap().status(), 404);
    let config = CcteamConfig {
        projects: vec![ProjectEntry {
            slug: "demo".into(),
            path: paths.project_dir("demo"),
            host: "satellite".into(),
            remote_slug: Some("demo".into()),
            remote_path: None,
            team: "dev".into(),
            installed_at: chrono::Utc::now(),
        }],
        ..Default::default()
    };
    config::save(&paths.root, &config).unwrap();
    assert_eq!(
        client
            .get(format!("{root}/file?path=web/index.html"))
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap()
            .status(),
        501
    );
    std::fs::write(config::config_path(&paths.root), "projects: [not valid").unwrap();
    assert_eq!(
        client
            .get(format!("{root}/files"))
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
}

async fn fixture() -> (TempDir, CcteamPaths, SocketAddr, reqwest::Client) {
    let tmp = TempDir::new().unwrap();
    let paths = CcteamPaths {
        root: tmp.path().join("home"),
        projects_root: tmp.path().join("projects"),
    };
    for slug in ["demo", "other"] {
        ProjectState::initial(slug.to_string())
            .save(&paths.project_state(slug))
            .unwrap();
    }
    let root = paths.project_dir("demo");
    std::fs::create_dir_all(root.join("web/assets")).unwrap();
    std::fs::write(root.join("web/index.html"), "<link rel=stylesheet href=assets/style.css><h1>Hello</h1><img alt=dot src=assets/dot.svg><script type=module src=assets/app.js></script>").unwrap();
    std::fs::write(root.join("web/assets/style.css"), "h1 { color: red }").unwrap();
    std::fs::write(
        root.join("web/assets/app.js"),
        "import { loaded } from './helper.js'; document.body.dataset.loaded = loaded",
    )
    .unwrap();
    std::fs::write(
        root.join("web/assets/helper.js"),
        "export const loaded = 'yes'",
    )
    .unwrap();
    std::fs::write(root.join("web/assets/dot.svg"), "<svg xmlns='http://www.w3.org/2000/svg' width='3' height='3'><rect width='3' height='3' fill='red'/></svg>").unwrap();
    std::fs::write(root.join(".env"), "PRIVATE_TOKEN=secret").unwrap();
    std::fs::create_dir(root.join("node_modules")).unwrap();
    std::fs::write(root.join("node_modules/huge.js"), "ignored").unwrap();
    std::fs::write(root.join("binary.bin"), b"a\0b").unwrap();
    std::fs::write(root.join("web/private.rs"), "server-only source").unwrap();
    std::fs::write(root.join("web/README.md"), "# Markdown document\n\n[Section](#details)\n\n| Name | Value |\n| --- | --- |\n| hello | world |\n\n- [x] finished\n\n```rust\nfn main() {}\n```\n\n![dot](assets/dot.svg)\n\n[Next](next.markdown)\n\n## Details\n\n<script>parent.document.body.textContent='unsafe'</script>").unwrap();
    std::fs::write(root.join("web/next.markdown"), "# Next document").unwrap();
    std::fs::write(root.join("outside.html"), "outside preview directory").unwrap();
    std::fs::write(root.join("large.txt"), vec![b'a'; 2 * 1024 * 1024 + 1]).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router_with_state(AppState::with_auth(
        paths.clone(),
        AuthState::enabled(TOKEN.into()),
    ));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (
        tmp,
        paths,
        addr,
        reqwest::Client::builder().no_proxy().build().unwrap(),
    )
}

#[tokio::test]
async fn bounded_read_only_files_hide_internal_paths_and_reject_escapes() {
    let (_tmp, paths, addr, client) = fixture().await;
    let base = format!("http://{addr}/api/v1/projects/demo");
    assert_eq!(
        client
            .get(format!("{base}/files"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let response: Value = client
        .get(format!("{base}/files"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names = response["paths"].as_array().unwrap();
    assert!(names.contains(&json!("web/index.html")));
    assert!(!names.iter().any(|p| p.as_str().unwrap().contains(".env")
        || p.as_str().unwrap().contains("node_modules")
        || p.as_str().unwrap().contains(".ccteam")));
    for (path, status) in [
        ("web/index.html", 200),
        ("../secret", 403),
        (".env", 403),
        ("node_modules/huge.js", 403),
        ("large.txt", 413),
    ] {
        let response = client
            .get(format!("{base}/file"))
            .query(&[("path", path)])
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
    let binary: Value = client
        .get(format!("{base}/file?path=binary.bin"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(binary["binary"], true);
    assert!(binary["content"].is_null());
    #[cfg(unix)]
    {
        nix::unistd::mkfifo(
            &paths.project_dir("demo").join("pipe.txt"),
            nix::sys::stat::Mode::S_IRUSR,
        )
        .unwrap();
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client
                .get(format!("{base}/file?path=pipe.txt"))
                .bearer_auth(format!("ccteam:{TOKEN}"))
                .send(),
        )
        .await
        .expect("FIFO must not hang")
        .unwrap();
        assert_eq!(response.status(), 404);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", paths.project_dir("demo").join("escape.txt"))
            .unwrap();
        assert_eq!(
            client
                .get(format!("{base}/file?path=escape.txt"))
                .bearer_auth(format!("ccteam:{TOKEN}"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Chromium integration: make test-files-browser"]
async fn preview_runs_relative_modules_and_css_inside_an_opaque_browser_sandbox() {
    let (_tmp, _paths, addr, client) = fixture().await;
    let link: Value = client
        .post(format!("http://{addr}/api/v1/projects/demo/files/preview"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .json(&json!({"path":"web/index.html"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/tests/file-preview-browser.mjs");
    let markdown: Value = client
        .post(format!("http://{addr}/api/v1/projects/demo/files/preview"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .json(&json!({"path":"web/README.md"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let previews = [&link, &markdown].map(|link| link["url"].as_str().unwrap().to_string());
    // #265 — the short links behave exactly like the previews they stand for.
    let shares = [
        share(&client, addr, "web/index.html").await,
        share(&client, addr, "web/README.md").await,
    ];
    for urls in [previews, shares] {
        let status = tokio::process::Command::new("node")
            .arg(&script)
            .arg(format!("http://{addr}"))
            .args(&urls)
            .status()
            .await
            .unwrap();
        assert!(status.success(), "Chromium verification failed: {urls:?}");
    }
}

#[tokio::test]
async fn preview_capability_loads_relative_assets_without_login_and_cannot_cross_projects() {
    let (_tmp, _paths, addr, client) = fixture().await;
    let base = format!("http://{addr}");
    let link: Value = client
        .post(format!("{base}/api/v1/projects/demo/files/preview"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .json(&json!({"path":"web/index.html"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // #263 — open to anyone for 24 hours (signed-in users: no limit).
    assert_eq!(link["expires_in"], 24 * 60 * 60);
    let url = link["url"].as_str().unwrap();
    let response = client.get(format!("{base}{url}")).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(csp.contains("sandbox allow-scripts"));
    assert!(!csp.contains("allow-same-origin"));
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert!(response.headers().get("set-cookie").is_none());
    let asset = url.replace("index.html", "assets/app.js");
    let response = client
        .get(format!("{base}{asset}"))
        .header("Origin", "null")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    assert!(response.text().await.unwrap().contains("dataset.loaded"));
    let wrong_project = url.replace("/projects/demo/", "/projects/other/");
    assert_eq!(
        client
            .get(format!("{base}{wrong_project}"))
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let private = url.replace("web/index.html", ".env");
    assert_eq!(
        client
            .get(format!("{base}{private}"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for path in [
        url.replace("web/index.html", "outside.html"),
        url.replace("index.html", "private.rs"),
        url.replace("index.html", "README.md"),
    ] {
        assert_eq!(
            client
                .get(format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        client
            .get(format!(
                "{base}/api/v1/projects/demo/files/preview/bad/web/index.html"
            ))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

/// Share `path` of the demo project as the admin; returns the link's URL path.
async fn share(client: &reqwest::Client, addr: SocketAddr, path: &str) -> String {
    let response = client
        .post(format!("http://{addr}/api/v1/projects/demo/files/share"))
        .bearer_auth(format!("ccteam:{TOKEN}"))
        .json(&json!({ "path": path }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{path}");
    let link: Value = response.json().await.unwrap();
    // #263 — open to anyone for 24 hours; a reused link reports what is left.
    let left = link["expires_in"].as_u64().unwrap();
    assert!((24 * 3600 - 60..=24 * 3600).contains(&left), "{left}");
    link["url"].as_str().unwrap().to_string()
}

fn share_record(paths: &CcteamPaths, url: &str) -> std::path::PathBuf {
    let id = url.trim_matches('/').strip_prefix("s/").unwrap();
    paths.file_shares_dir().join(format!("{id}.json"))
}

/// #265 — a share link is short, names nothing, and opens without a login with
/// exactly the reach of the preview it stands for.
#[tokio::test]
async fn short_share_links_open_the_document_and_its_assets_without_login() {
    let (_tmp, paths, addr, client) = fixture().await;
    let base = format!("http://{addr}");
    let deep = paths.project_dir("demo").join("web/季度方案");
    std::fs::create_dir(&deep).unwrap();
    std::fs::write(deep.join("对比 #1.html"), "<h1>Deep</h1>").unwrap();
    for (path, content) in [
        ("web/季度方案/对比 #1.html", "<h1>Deep</h1>"),
        ("outside.html", "outside preview directory"),
        ("web/README.md", "<table>"),
        ("web/index.html", "<h1>Hello</h1>"),
    ] {
        let url = share(&client, addr, path).await;
        assert_eq!(url.len(), "/s/0123456789ab/".len(), "{url}");
        let response = client.get(format!("{base}{url}")).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert!(response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox"));
        assert!(response.headers().get("set-cookie").is_none());
        assert!(response.text().await.unwrap().contains(content), "{path}");
    }

    // "Copy" then "open" is one share, not two.
    let url = share(&client, addr, "web/index.html").await;
    assert_eq!(share(&client, addr, "web/index.html").await, url);
    // The page's own relative URLs resolve under the link.
    let asset = client
        .get(format!("{base}{url}assets/app.js"))
        .header("Origin", "null")
        .send()
        .await
        .unwrap();
    assert_eq!(asset.status(), 200);
    assert_eq!(asset.headers()["access-control-allow-origin"], "*");
    assert!(asset.text().await.unwrap().contains("dataset.loaded"));
    // A link that lost its final slash still lands on the page.
    let bare = client
        .get(format!("{base}{}?v=1", url.trim_end_matches('/')))
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 200);
    assert_eq!(bare.url().as_str(), format!("{base}{url}?v=1"));

    for (resource, status) in [
        ("private.rs", 403),
        ("README.md", 403),
        ("..%2Foutside.html", 403),
        ("missing.css", 404),
    ] {
        let response = client
            .get(format!("{base}{url}{resource}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{resource}");
    }
    // Read-only, and a login does not make up for a link that never existed.
    for request in [
        client.post(format!("{base}{url}")),
        client.get(format!("{base}/s/0123456789ab/")),
        client.get(format!("{base}/s/users/")),
        client.get(format!("{base}/s/")),
    ] {
        let response = request
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert!([401, 404].contains(&response.status().as_u16()));
    }
    // Only documents the console can preview are shareable, and only signed in.
    for (path, status) in [("web/private.rs", 404), (".env", 404), ("../x.html", 404)] {
        let response = client
            .post(format!("{base}/api/v1/projects/demo/files/share"))
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .json(&json!({ "path": path }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
    let anonymous = client
        .post(format!("{base}/api/v1/projects/demo/files/share"))
        .json(&json!({"path":"web/index.html"}))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    // Deleting the record voids this link at once, and no other.
    let other = share(&client, addr, "outside.html").await;
    std::fs::remove_file(share_record(&paths, &url)).unwrap();
    for (url, status) in [(&url, 401), (&other, 200)] {
        let response = client.get(format!("{base}{url}")).send().await.unwrap();
        assert_eq!(response.status(), status);
    }
}

/// #265 — the short URL names no project, but the project ACL still gates it.
#[tokio::test]
async fn short_share_links_die_with_the_sharers_access() {
    use ccteam_core::tenants::TenantRegistry;
    let (_tmp, paths, addr, client) = fixture().await;
    let mut registry = TenantRegistry::default();
    let alice = registry.add("alice");
    registry.save(&paths.users_dir()).unwrap();
    let mint = || {
        client
            .post(format!("http://{addr}/api/v1/projects/demo/files/share"))
            .bearer_auth(format!("ccteam:{}", alice.web_token))
            .json(&json!({"path":"web/index.html"}))
            .send()
    };
    assert_eq!(mint().await.unwrap().status(), 404, "not her project yet");
    let mut state = ProjectState::load(&paths.project_state("demo")).unwrap();
    state.owner = Some(format!("user:{}", alice.id));
    state.save(&paths.project_state("demo")).unwrap();
    let link: Value = mint().await.unwrap().json().await.unwrap();
    let url = format!("http://{addr}{}", link["url"].as_str().unwrap());
    let asset = format!("{url}assets/style.css");
    for url in [&url, &asset] {
        assert_eq!(client.get(url).send().await.unwrap().status(), 200);
    }
    state.owner = Some("user:web-api".into());
    state.save(&paths.project_state("demo")).unwrap();
    for url in [&url, &asset] {
        // Not even for a visitor who can see the project: the link is alice's.
        let response = client
            .get(url)
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
    }
    state.owner = Some(format!("user:{}", alice.id));
    state.save(&paths.project_state("demo")).unwrap();
    assert_eq!(client.get(&url).send().await.unwrap().status(), 200);
    registry.remove(&alice.id);
    registry.save(&paths.users_dir()).unwrap();
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
}

/// #263 on a short link: past 24 hours it opens only for a signed-in visitor,
/// who gets the same share under a signed pass — no new record to outlive it.
#[tokio::test]
async fn aged_short_share_links_renew_for_signed_in_visitors_only() {
    let (_tmp, paths, addr, _client) = fixture().await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://{addr}");
    let url = share(&client, addr, "web/index.html").await;
    let other = share(&client, addr, "outside.html").await;
    for url in [&url, &other] {
        let record = share_record(&paths, url);
        let mut stored: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        stored["created"] = json!(stored["created"].as_u64().unwrap() - 24 * 3600 - 1);
        std::fs::write(&record, stored.to_string()).unwrap();
    }

    for resource in ["", "assets/style.css"] {
        let response = client
            .get(format!("{base}{url}{resource}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401, "{resource}");
        assert!(response.text().await.unwrap().contains("24"));
    }
    let response = client
        .get(format!("{base}{url}?v=1"))
        .header("Cookie", format!("ccteam_token={TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 307);
    let renewed = response.headers()["location"].to_str().unwrap();
    let id = url.trim_end_matches('/');
    assert!(renewed.starts_with(&format!("{id}.")), "{renewed}");
    let renewed = renewed.strip_suffix("?v=1").unwrap();
    assert_eq!(renewed.len(), url.len() + 1 + 22);
    // The page's own requests carry no cookie, and anyone may open it again.
    for resource in ["", "assets/style.css"] {
        let response = client
            .get(format!("{base}{renewed}{resource}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{resource}");
    }
    // The pass belongs to this share, and the link it came from stays closed.
    let forged = renewed.replacen(id, other.trim_end_matches('/'), 1);
    for url in [forged.as_str(), url.as_str(), &format!("{id}.x/")] {
        let response = client.get(format!("{base}{url}")).send().await.unwrap();
        assert_eq!(response.status(), 401, "{url}");
    }
    assert_eq!(
        std::fs::read_dir(paths.file_shares_dir()).unwrap().count(),
        2,
        "renewing stores nothing"
    );
    std::fs::remove_file(share_record(&paths, &url)).unwrap();
    let response = client.get(format!("{base}{renewed}")).send().await.unwrap();
    assert_eq!(response.status(), 401, "a deleted share voids its passes");
}

#[tokio::test]
async fn files_dir_query_lists_subdirectories_and_enforces_containment() {
    let (_tmp, paths, addr, client) = fixture().await;
    let base = format!("http://{addr}/api/v1/projects/demo");

    // Listing a specific subdirectory (with or without trailing slash) returns
    // only that subtree's project-relative entries.
    for dir in ["web", "web/", "web/assets"] {
        let resp = client
            .get(format!("{base}/files"))
            .query(&[("dir", dir)])
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "dir={dir}");
        let body: Value = resp.json().await.unwrap();
        let names = body["paths"].as_array().unwrap();
        assert!(body["unloaded_dirs"].as_array().unwrap().is_empty());
        assert_eq!(body["truncated"], false);
        if dir.starts_with("web/assets") {
            assert!(names.contains(&json!("web/assets/style.css")));
            assert!(!names.contains(&json!("web/index.html")));
        } else {
            assert!(names.contains(&json!("web/index.html")));
            assert!(names.contains(&json!("web/assets/style.css")));
            assert!(!names.contains(&json!("outside.html")));
        }
    }

    // Security & invalid-target checks on `?dir=...`.
    for (dir, expected) in [
        ("../other", 403),
        ("/etc", 403),
        ("/", 403),
        ("node_modules", 403),
        (".ccteam", 403),
        ("does-not-exist", 404),
        ("web/index.html", 404),
    ] {
        let resp = client
            .get(format!("{base}/files"))
            .query(&[("dir", dir)])
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), expected, "dir={dir}");
    }

    // Symlink escape inside `?dir=...` is forbidden.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "nope").unwrap();
        std::os::unix::fs::symlink(outside.path(), paths.project_dir("demo").join("escape_dir"))
            .unwrap();
        let resp = client
            .get(format!("{base}/files"))
            .query(&[("dir", "escape_dir")])
            .bearer_auth(format!("ccteam:{TOKEN}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403);
    }
}

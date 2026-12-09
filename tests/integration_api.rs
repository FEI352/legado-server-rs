use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use legado_server_rs::app::AppState;
use legado_server_rs::config::ServerConfig;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Cursor;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tower::ServiceExt;
use zip::ZipArchive;

fn test_state(tmp: &tempfile::TempDir) -> AppState {
    let mut env = BTreeMap::new();
    env.insert("LEGADO_DATA_DIR".into(), tmp.path().display().to_string());
    env.insert("ADMIN_PASSWORD".into(), "admin12345".into());
    env.insert("LEGADO_SECURE_COOKIES".into(), "false".into());
    let cfg = ServerConfig::from_sources(&BTreeMap::new(), &env).unwrap();
    AppState::initialize(cfg).unwrap()
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn login(app: &axum::Router) -> (String, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"password":"admin12345"}"#))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let v = body_json(resp).await;
    let csrf = v["csrfToken"].as_str().unwrap().to_string();
    (cookie, csrf)
}

#[tokio::test]
async fn full_api_auth_sources_shelf_local_bookmarks_rules_backup_webdav_and_static() {
    let tmp = tempfile::tempdir().unwrap();
    let st = test_state(&tmp);
    let app = st.router();

    // 1. Health & static React 19 SPA & Kindle /simple/
    let r = app.clone().oneshot(Request::get("/healthz").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["status"], "ok");

    let r_idx = app.clone().oneshot(Request::get("/").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_idx.status(), StatusCode::OK);
    assert!(r_idx.headers().get(header::CACHE_CONTROL).unwrap().to_str().unwrap().contains("no-cache"));
    let html = String::from_utf8(axum::body::to_bytes(r_idx.into_body(), 2 * 1024 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(html.contains("<div id=\"root\">"));

    let r_kindle = app.clone().oneshot(Request::get("/kindle").body(Body::empty()).unwrap()).await.unwrap();
    assert!(r_kindle.status().is_redirection());
    assert_eq!(r_kindle.headers().get(header::LOCATION).unwrap(), "/simple/");

    let r_simple = app.clone().oneshot(Request::get("/simple/").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_simple.status(), StatusCode::OK);

    // 2. Auth + CSRF protection
    let r_unauth = app.clone().oneshot(Request::get("/api/sources").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

    let (cookie, csrf) = login(&app).await;

    let r_sess = app.clone().oneshot(
        Request::get("/api/auth/session")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    let sess_v = body_json(r_sess).await;
    assert_eq!(sess_v["authenticated"], true);
    assert_eq!(sess_v["csrfToken"], csrf);

    // Reject missing CSRF on write
    let r_no_csrf = app.clone().oneshot(
        Request::post("/api/bookshelf/groups")
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"奇幻"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_no_csrf.status(), StatusCode::FORBIDDEN);

    // 3. Locale & Auto-Cache settings
    let r_loc = app.clone().oneshot(
        Request::put("/api/settings/locale")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"locale":"ja"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_loc.status(), StatusCode::OK);
    assert_eq!(body_json(r_loc).await["locale"], "ja-JP");

    let r_ac = app.clone().oneshot(
        Request::put("/api/auto-cache/settings")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"novelEnabled":true,"novelIntervalHours":2.5,"comicIgnoreQuota":true}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_ac.status(), StatusCode::OK);
    let ac_v = body_json(r_ac).await;
    assert_eq!(ac_v["novelEnabled"], true);
    assert_eq!(ac_v["novelIntervalHours"], 2.5);
    assert_eq!(ac_v["comicIgnoreQuota"], true);

    // 4. Sources preview-json + commit + picker + optimistic version conflict
    let src_json = r#"[{"bookSourceUrl":"https://demo.site","bookSourceName":"演示书源","bookSourceGroup":"测试组","enabled":true,"searchUrl":"https://demo.site/s?q={{key}}"}]"#;
    let r_prev = app.clone().oneshot(
        Request::post("/api/sources/import-json/preview")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"content": src_json, "label": "upload.json"}).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_prev.status(), StatusCode::OK);
    let prev_v = body_json(r_prev).await;
    assert_eq!(prev_v["newCount"], 1);
    let token = prev_v["token"].as_str().unwrap().to_string();

    let r_commit = app.clone().oneshot(
        Request::post("/api/sources/import-url/commit")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"token": token, "selected": [0], "group": "精品"}).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_commit.status(), StatusCode::OK);
    assert_eq!(body_json(r_commit).await["imported"], 1);

    let r_pick = app.clone().oneshot(
        Request::get("/api/sources/picker?q=%E6%BC%94%E7%A4%BA&group=%E7%B2%BE%E5%93%81")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_pick.status(), StatusCode::OK);
    assert_eq!(body_json(r_pick).await["total"], 1);

    // Optimistic version conflict on PUT /api/sources/{id}
    let r_conflict = app.clone().oneshot(
        Request::put("/api/sources/https%3A%2F%2Fdemo.site")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"json": r#"{"bookSourceUrl":"https://demo.site","bookSourceName":"改名"}"#, "version": 999}).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_conflict.status(), StatusCode::CONFLICT);

    // 5. Book groups + Local TXT upload + chapters + content + global search + replace rules + reclean
    let r_grp = app.clone().oneshot(
        Request::post("/api/bookshelf/groups")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"科幻","isPrivate":false}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_grp.status(), StatusCode::CREATED);

    let boundary = "----LegadoBoundary777";
    let mp_body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"《群星》 作者：测试君.txt\"\r\nContent-Type: text/plain\r\n\r\n第一章 启航\n这里是隐藏广告词和正文星海故事。\n第二章 远行\n飞船穿越星门。\r\n--{b}--\r\n",
        b = boundary
    );
    let r_up = app.clone().oneshot(
        Request::post("/api/bookshelf/import-local")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
            .body(Body::from(mp_body))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_up.status(), StatusCode::OK);
    let up_v = body_json(r_up).await;
    assert_eq!(up_v["imported"], 1);
    let local_book_url = up_v["results"][0]["bookUrl"].as_str().unwrap().to_string();

    // Global local content search
    let r_lsearch = app.clone().oneshot(
        Request::post("/api/search/local")
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"mode":"content","query":"星海故事"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_lsearch.status(), StatusCode::OK);
    assert_eq!(body_json(r_lsearch).await["total"], 1);

    // Replace rule + reclean
    let r_rr = app.clone().oneshot(
        Request::post("/api/replace-rules")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"清广告","pattern":"隐藏广告词","replacement":"","isRegex":false,"scopeContent":true,"isEnabled":true}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_rr.status(), StatusCode::OK);

    let r_reclean = app.clone().oneshot(
        Request::post("/api/bookshelf/reclean")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"sourceId": "loc_book", "bookUrl": local_book_url}).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_reclean.status(), StatusCode::OK);
    assert_eq!(body_json(r_reclean).await["recleanedChapters"], 2);

    let ch1_url = format!("{local_book_url}/chapter_1");
    let r_cont = app.clone().oneshot(
        Request::post("/api/books/content")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"sourceId": "loc_book", "bookUrl": local_book_url, "chapterUrl": ch1_url}).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_cont.status(), StatusCode::OK);
    let cont_v = body_json(r_cont).await;
    assert!(!cont_v["content"].as_str().unwrap().contains("隐藏广告词"));
    assert!(cont_v["content"].as_str().unwrap().contains("正文星海故事"));

    // 6. Save bookshelf online book + bookmark + reading progress + progress sync
    let r_bs = app.clone().oneshot(
        Request::post("/api/bookshelf")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "sourceId": "https://demo.site",
                "bookUrl": "https://demo.site/book/42",
                "name": "云端测试书",
                "author": "云作者",
                "tocUrl": "https://demo.site/book/42/toc",
                "groupName": "科幻"
            }).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_bs.status(), StatusCode::OK);

    let r_prog = app.clone().oneshot(
        Request::put("/api/reading-progress")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "sourceId": "https://demo.site",
                "bookUrl": "https://demo.site/book/42",
                "chapterUrl": "https://demo.site/book/42/c5",
                "chapterIndex": 5,
                "scrollPosition": 0.5,
                "chapterTitle": "第五章"
            }).to_string()))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_prog.status(), StatusCode::OK);

    let r_bm = app.clone().oneshot(
        Request::post("/api/bookmarks")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"bookName":"云端测试书","bookAuthor":"云作者","chapterIndex":5,"chapterName":"第五章","chapterPos":12,"bookText":"摘录","content":"批注"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_bm.status(), StatusCode::OK);

    // 7. WebDAV Class 1/2 protocol (OPTIONS, MKCOL, PUT, GET Range 206, PROPFIND Depth 1 & infinity 403, LOCK/UNLOCK)
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("anyuser:admin12345"));
    let r_opt = app.clone().oneshot(Request::builder().method(Method::OPTIONS).uri("/webdav").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_opt.status(), StatusCode::OK);
    assert_eq!(r_opt.headers().get("DAV").unwrap(), "1, 2");

    let mkcol = Method::from_bytes(b"MKCOL").unwrap();
    let r_mk = app.clone().oneshot(Request::builder().method(mkcol).uri("/webdav/testdir").header(header::AUTHORIZATION, &basic).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_mk.status(), StatusCode::CREATED);

    let r_put = app.clone().oneshot(Request::builder().method(Method::PUT).uri("/webdav/testdir/hello.txt").header(header::AUTHORIZATION, &basic).body(Body::from("0123456789")).unwrap()).await.unwrap();
    assert_eq!(r_put.status(), StatusCode::CREATED);

    let r_rng = app.clone().oneshot(
        Request::get("/webdav/testdir/hello.txt")
            .header(header::AUTHORIZATION, &basic)
            .header(header::RANGE, "bytes=2-5")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_rng.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r_rng.headers().get(header::CONTENT_RANGE).unwrap(), "bytes 2-5/10");
    let slice = axum::body::to_bytes(r_rng.into_body(), 1024).await.unwrap();
    assert_eq!(&slice[..], b"2345");

    let propfind = Method::from_bytes(b"PROPFIND").unwrap();
    let r_pf = app.clone().oneshot(
        Request::builder()
            .method(propfind.clone())
            .uri("/webdav/testdir")
            .header(header::AUTHORIZATION, &basic)
            .header("Depth", "1")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_pf.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(axum::body::to_bytes(r_pf.into_body(), 65536).await.unwrap().to_vec()).unwrap();
    assert!(xml.contains("hello.txt"));

    let r_pfinf = app.clone().oneshot(
        Request::builder()
            .method(propfind)
            .uri("/webdav/testdir")
            .header(header::AUTHORIZATION, &basic)
            .header("Depth", "infinity")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_pfinf.status(), StatusCode::FORBIDDEN);

    // 8. Export 7-file Legado Backup ZIP -> inspect ZIP -> re-import into fresh DB!
    let r_exp = app.clone().oneshot(
        Request::post("/api/webdav/export")
            .header(header::AUTHORIZATION, &basic)
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_exp.status(), StatusCode::OK);
    let exp_v = body_json(r_exp).await;
    let rel_zip = exp_v["path"].as_str().unwrap().to_string();
    let zip_path = st.webdav.resolve(&rel_zip).unwrap();
    let zip_bytes = std::fs::read(&zip_path).unwrap();
    {
        let mut z = ZipArchive::new(Cursor::new(&zip_bytes)).unwrap();
        let names: Vec<String> = (0..z.len()).map(|i| z.by_index(i).unwrap().name().to_string()).collect();
        assert_eq!(names, vec![
            "bookGroup.json",
            "bookmark.json",
            "bookshelf.json",
            "bookSource.json",
            "httpTTS.json",
            "replaceRule.json",
            "rssSources.json",
        ]);
    }

    // Re-import into brand-new database
    let tmp2 = tempfile::tempdir().unwrap();
    let st2 = test_state(&tmp2);
    let summary = st2.backup.import_zip_bytes(&zip_bytes).unwrap();
    assert_eq!(summary.sources, 1);
    assert_eq!(summary.rules, 1);
    assert_eq!(summary.books, 1); // online book imported; local book skipped
    assert_eq!(summary.skipped_local, 1);
    assert_eq!(summary.bookmarks, 1);

    // 9. TTS voices & session control
    let r_voices = app.clone().oneshot(Request::get("/api/tts/voices").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r_voices.status(), StatusCode::OK);
    assert_eq!(body_json(r_voices).await.as_array().unwrap().len(), 13);

    let r_ts = app.clone().oneshot(
        Request::post("/api/tts/session")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_ts.status(), StatusCode::OK);
    let sid = body_json(r_ts).await["sessionId"].as_str().unwrap().to_string();

    let r_ctl = app.clone().oneshot(
        Request::post(format!("/api/tts/session/{sid}/control"))
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"action":"pause"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_ctl.status(), StatusCode::OK);

    let r_del = app.clone().oneshot(
        Request::delete(format!("/api/tts/session/{sid}"))
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_del.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn live_websocket_search_stream_auth_and_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let st = test_state(&tmp);
    let (_, csrf) = st.db.create_session().unwrap();
    let app = st.router();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Unauthenticated WS gets closed with 1008
    let (mut ws_bad, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/search/stream?csrf=invalid"))
        .await
        .unwrap();
    if let Some(Ok(WsMsg::Close(Some(cf)))) = ws_bad.next().await {
        assert_eq!(cf.code, tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Policy);
    } else {
        panic!("expected 1008 policy close frame");
    }

    // 2. Authenticated WS receives start -> done
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/search/stream?csrf={csrf}"))
        .await
        .unwrap();
    ws.send(WsMsg::Text(r#"{"keyword":"三体"}"#.into())).await.unwrap();

    let mut types = Vec::new();
    while let Some(Ok(msg)) = ws.next().await {
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            types.push(v["type"].as_str().unwrap().to_string());
        } else if let WsMsg::Close(_) = msg {
            break;
        }
    }
    assert_eq!(types, vec!["start", "done"]);
}

#[tokio::test]
async fn trusted_proxy_sso_authenticates_and_blocks_spoofing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = BTreeMap::new();
    env.insert("LEGADO_DATA_DIR".into(), tmp.path().display().to_string());
    env.insert("ADMIN_PASSWORD".into(), "admin12345".into());
    env.insert("LEGADO_SECURE_COOKIES".into(), "false".into());
    env.insert("LEGADO_TRUSTED_PROXY_SECRET".into(), "proxy-secret-xyz".into());
    let cfg = ServerConfig::from_sources(&BTreeMap::new(), &env).unwrap();
    let st = AppState::initialize(cfg).unwrap();
    let app = st.router();

    // Spoofed secret must be rejected
    let r_spoof = app.clone().oneshot(
        Request::get("/api/bookshelf")
            .header("X-Legado-Proxy-Email", "evil@example.com")
            .header("X-Legado-Proxy-Secret", "wrong-secret")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_spoof.status(), StatusCode::UNAUTHORIZED);

    // Valid trusted proxy auto-provisions session + CSRF on /api/auth/session
    let r_sess = app.clone().oneshot(
        Request::get("/api/auth/session")
            .header("X-Legado-Proxy-Email", "user@ching.icu")
            .header("X-Legado-Proxy-Secret", "proxy-secret-xyz")
            .body(Body::empty())
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_sess.status(), StatusCode::OK);
    let sess_v = body_json(r_sess).await;
    assert_eq!(sess_v["authenticated"], true);
    assert!(!sess_v["csrfToken"].as_str().unwrap().is_empty());

    // Write via trusted proxy + same-origin succeeds without manual password login
    let r_write = app.clone().oneshot(
        Request::post("/api/bookshelf/groups")
            .header("X-Legado-Proxy-Email", "user@ching.icu")
            .header("X-Legado-Proxy-Secret", "proxy-secret-xyz")
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"SSO分组"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_write.status(), StatusCode::CREATED);

    // Cross-site write even with proxy header must be rejected
    let r_csrf_block = app.clone().oneshot(
        Request::post("/api/bookshelf/groups")
            .header("X-Legado-Proxy-Email", "user@ching.icu")
            .header("X-Legado-Proxy-Secret", "proxy-secret-xyz")
            .header("Sec-Fetch-Site", "cross-site")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"恶意分组"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(r_csrf_block.status(), StatusCode::FORBIDDEN);
}

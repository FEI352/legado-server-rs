use crate::db::Database;
use aes::{Aes128, Aes192, Aes256};
use base64::Engine;
use cipher::block_padding::{NoPadding, Pkcs7};
use cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit};
use dashmap::DashMap;
use des::Des;
use md5::{Digest as Md5Digest, Md5};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rquickjs::{context::EvalOptions, Context, Function, Runtime};
use scraper::{Html, Selector};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const JS_MEM_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const JS_TIMEOUT_MS: u64 = 120_000;
const WEBVIEW_UA: &str = "Mozilla/5.0 (Linux; Android 13; Pixel 5 Build/TQ3A.230805.001; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/131.0.0.0 Mobile Safari/537.36";

static SESSION_STORE: Lazy<DashMap<String, String>> = Lazy::new(DashMap::new);

pub type FetchCallback = Arc<dyn Fn(&str, Option<&str>) -> Result<String, String> + Send + Sync>;
pub type NodeExtractCallback = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct BookContext {
    pub book_url: String,
    pub toc_url: String,
    pub name: String,
    pub author: String,
    pub kind: String,
    pub book_kind: String,
    pub variables: HashMap<String, String>,
    pub dirty: bool,
}

impl BookContext {
    pub fn numeric_type(&self) -> i32 {
        match self.book_kind.as_str() {
            "audio" => 1,
            "comic" => 2,
            _ => 0,
        }
    }

    pub fn from_db(db: &Database, source_id: &str, book_url: &str) -> Self {
        let shelf = db.get_shelf_book(source_id, book_url).ok().flatten();
        let vars = db.get_book_variables(source_id, book_url);
        if let Some(s) = shelf {
            Self {
                book_url: s.book_url,
                toc_url: s.toc_url,
                name: s.name,
                author: s.author.unwrap_or_default(),
                kind: String::new(),
                book_kind: s.book_kind,
                variables: vars,
                dirty: false,
            }
        } else {
            Self {
                book_url: book_url.to_string(),
                toc_url: book_url.to_string(),
                name: String::new(),
                author: String::new(),
                kind: String::new(),
                book_kind: db.get_book_kind(source_id, book_url),
                variables: vars,
                dirty: false,
            }
        }
    }

    pub fn persist_if_dirty(&self, db: &Database, source_id: &str) {
        if self.dirty && !source_id.is_empty() && !self.book_url.is_empty() {
            let _ = db.save_book_variables(source_id, &self.book_url, &self.variables);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct JsExecutionContext {
    pub source_id: String,
    pub source_name: String,
    pub source_comment: String,
    pub js_lib: String,
    pub initial_login_info: HashMap<String, String>,
    pub book: BookContext,
    pub chapter_index: i32,
    pub chapter_title: String,
    pub chapter_url: String,
    pub toast_messages: Vec<String>,
    pub open_url: Option<String>,
    pub copy_text: Option<String>,
    pub re_render_ui: bool,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct JsSandbox {
    pub db: Option<Database>,
    pub fetcher: Option<FetchCallback>,
    pub node_extractor: Option<NodeExtractCallback>,
    last_error: Arc<Mutex<Option<String>>>,
}

impl Default for JsSandbox {
    fn default() -> Self {
        Self::new(None, None, None)
    }
}

impl JsSandbox {
    pub fn new(
        db: Option<Database>,
        fetcher: Option<FetchCallback>,
        node_extractor: Option<NodeExtractCallback>,
    ) -> Self {
        Self {
            db,
            fetcher,
            node_extractor,
            last_error: Arc::new(Mutex::new(None)),
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    pub fn eval(
        &self,
        raw_script: &str,
        bindings: &Map<String, Value>,
        exec_ctx: &mut JsExecutionContext,
    ) -> Option<String> {
        let stripped = strip_js_prefix(raw_script);
        if stripped.is_empty() {
            return None;
        }
        let rt = match Runtime::new() {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("QuickJS runtime init failed: {e}");
                *self.last_error.lock() = Some(msg.clone());
                exec_ctx.last_error = Some(msg);
                return None;
            }
        };
        rt.set_memory_limit(JS_MEM_LIMIT_BYTES);
        let deadline = Instant::now() + Duration::from_millis(JS_TIMEOUT_MS);
        rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));

        let qctx = match Context::full(&rt) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("QuickJS context init failed: {e}");
                *self.last_error.lock() = Some(msg.clone());
                exec_ctx.last_error = Some(msg);
                return None;
            }
        };

        let resolved_source_id = if !exec_ctx.source_id.trim().is_empty() {
            exec_ctx.source_id.clone()
        } else {
            ["sourceId", "baseUrl", "bookSourceUrl"]
                .iter()
                .find_map(|k| bindings.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                .unwrap_or("")
                .to_string()
        };

        let shared_ctx = Arc::new(Mutex::new(exec_ctx.clone()));
        let db_opt = self.db.clone();
        let fetcher_opt = self.fetcher.clone();
        let extractor_opt = self.node_extractor.clone();

        let eval_result: Result<Option<String>, String> = qctx.with(|ctx| {
            let globals = ctx.globals();

            // Register native host functions
            {
                let f_opt = fetcher_opt.clone();
                let sid = resolved_source_id.clone();
                let func = Function::new(ctx.clone(), move |url: String| -> rquickjs::Result<String> {
                    if let Some(b64) = url.strip_prefix("data:text/html;base64,") {
                        return Ok(b64_decode_utf8(b64));
                    }
                    let Some(cb) = &f_opt else {
                        return Ok(String::new());
                    };
                    match cb(&url, if sid.is_empty() { None } else { Some(sid.as_str()) }) {
                        Ok(body) => Ok(body),
                        Err(e) => Err(rquickjs::Error::new_from_js_message("host", "fetch", e)),
                    }
                })
                .map_err(|e| e.to_string())?;
                globals.set("__host_fetch", func).map_err(|e| e.to_string())?;
            }

            {
                let func = Function::new(
                    ctx.clone(),
                    move |op: String, input: String, key: String, trans: String, iv: String| -> rquickjs::Result<String> {
                        let res = match op.as_str() {
                            "encrypt" => symmetric_encrypt(&input, &key, &trans, &iv),
                            "decrypt" => symmetric_decrypt(&input, &key, &trans, &iv),
                            _ => Err("unknown crypto op".into()),
                        };
                        res.map_err(|e| rquickjs::Error::new_from_js_message("host", "crypto", e))
                    },
                )
                .map_err(|e| e.to_string())?;
                globals.set("__host_crypto", func).map_err(|e| e.to_string())?;
            }

            {
                let f_md5 = Function::new(ctx.clone(), |s: String| md5_hex(&s)).map_err(|e| e.to_string())?;
                let f_b64e = Function::new(ctx.clone(), |s: String| {
                    base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
                }).map_err(|e| e.to_string())?;
                let f_b64d = Function::new(ctx.clone(), |s: String| b64_decode_utf8(&s)).map_err(|e| e.to_string())?;
                let f_hexe = Function::new(ctx.clone(), |s: String| hex::encode(s.as_bytes())).map_err(|e| e.to_string())?;
                let f_hexd = Function::new(ctx.clone(), |s: String| hex_decode_utf8(&s)).map_err(|e| e.to_string())?;
                let f_uuid = Function::new(ctx.clone(), || uuid::Uuid::new_v4().to_string()).map_err(|e| e.to_string())?;
                let f_tf = Function::new(ctx.clone(), |ms: f64| format_millis(ms as i64)).map_err(|e| e.to_string())?;
                let f_t2s = Function::new(ctx.clone(), |s: String| traditional_to_simplified(&s)).map_err(|e| e.to_string())?;
                let f_num = Function::new(ctx.clone(), |s: String| to_num_chapter(&s)).map_err(|e| e.to_string())?;
                let f_sget = Function::new(ctx.clone(), |k: String| -> Option<String> {
                    SESSION_STORE.get(&k).map(|v| v.value().clone())
                }).map_err(|e| e.to_string())?;
                let f_sput = Function::new(ctx.clone(), |k: String, v: String| -> String {
                    SESSION_STORE.insert(k, v.clone());
                    v
                }).map_err(|e| e.to_string())?;

                globals.set("__host_md5", f_md5).map_err(|e| e.to_string())?;
                globals.set("__host_b64e", f_b64e).map_err(|e| e.to_string())?;
                globals.set("__host_b64d", f_b64d).map_err(|e| e.to_string())?;
                globals.set("__host_hexe", f_hexe).map_err(|e| e.to_string())?;
                globals.set("__host_hexd", f_hexd).map_err(|e| e.to_string())?;
                globals.set("__host_uuid", f_uuid).map_err(|e| e.to_string())?;
                globals.set("__host_time_format", f_tf).map_err(|e| e.to_string())?;
                globals.set("__host_t2s", f_t2s).map_err(|e| e.to_string())?;
                globals.set("__host_to_num_chapter", f_num).map_err(|e| e.to_string())?;
                globals.set("__host_session_get", f_sget).map_err(|e| e.to_string())?;
                globals.set("__host_session_put", f_sput).map_err(|e| e.to_string())?;
            }

            {
                let ext_opt = extractor_opt.clone();
                let func = Function::new(ctx.clone(), move |doc: String, rule: String| -> String {
                    ext_opt
                        .as_ref()
                        .and_then(|f| f(&doc, &rule))
                        .unwrap_or_default()
                })
                .map_err(|e| e.to_string())?;
                globals.set("__host_node_extract", func).map_err(|e| e.to_string())?;
            }

            {
                let f_sel = Function::new(ctx.clone(), |html: String, css: String| -> String {
                    let doc = if html.trim_start().to_ascii_lowercase().starts_with("<!doctype")
                        || html.trim_start().to_ascii_lowercase().starts_with("<html")
                    {
                        Html::parse_document(&html)
                    } else {
                        Html::parse_fragment(&html)
                    };
                    let Ok(sel) = Selector::parse(css.trim()) else {
                        return "[]".into();
                    };
                    let items: Vec<String> = doc.root_element().select(&sel).map(|e| e.html()).collect();
                    serde_json::to_string(&items).unwrap_or_else(|_| "[]".into())
                }).map_err(|e| e.to_string())?;
                let f_txt = Function::new(ctx.clone(), |html: String| -> String {
                    let doc = Html::parse_fragment(&html);
                    doc.root_element().text().collect::<String>().trim().to_string()
                }).map_err(|e| e.to_string())?;
                let f_htm = Function::new(ctx.clone(), |html: String| -> String {
                    let doc = Html::parse_fragment(&html);
                    let mut els = doc.root_element().children().filter_map(scraper::ElementRef::wrap);
                    if let Some(first) = els.next() {
                        if els.next().is_none() {
                            return first.inner_html();
                        }
                    }
                    doc.root_element().inner_html()
                }).map_err(|e| e.to_string())?;
                let f_att = Function::new(ctx.clone(), |html: String, name: String| -> String {
                    let doc = Html::parse_fragment(&html);
                    let key = name.trim();
                    if key.is_empty() {
                        return String::new();
                    }
                    for child in doc.root_element().children() {
                        if let Some(el) = scraper::ElementRef::wrap(child) {
                            if let Some(val) = el.value().attr(key) {
                                return val.to_string();
                            }
                        }
                    }
                    String::new()
                }).map_err(|e| e.to_string())?;
                globals.set("__host_dom_select", f_sel).map_err(|e| e.to_string())?;
                globals.set("__host_dom_text", f_txt).map_err(|e| e.to_string())?;
                globals.set("__host_dom_html", f_htm).map_err(|e| e.to_string())?;
                globals.set("__host_dom_attr", f_att).map_err(|e| e.to_string())?;
            }

            {
                let c_ref = shared_ctx.clone();
                let db_ref = db_opt.clone();
                let sid = resolved_source_id.clone();
                let func = Function::new(
                    ctx.clone(),
                    move |op: String, a1: String, a2: String| -> String {
                        let mut st = c_ref.lock();
                        match op.as_str() {
                            "toast" => {
                                let t = a1.trim();
                                if !t.is_empty() {
                                    st.toast_messages.push(t.to_string());
                                }
                                String::new()
                            }
                            "openUrl" => {
                                if !a1.trim().is_empty() {
                                    st.open_url = Some(a1);
                                }
                                String::new()
                            }
                            "copyText" => {
                                st.copy_text = Some(a1);
                                String::new()
                            }
                            "reRenderUi" => {
                                st.re_render_ui = true;
                                String::new()
                            }
                            "upLoginData" => {
                                if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&a1) {
                                    st.initial_login_info.extend(map);
                                }
                                st.re_render_ui = true;
                                String::new()
                            }
                            "bookPutVar" => {
                                if a2 == "__LEGADO_UNDEF__" {
                                    st.book.variables.remove(&a1);
                                } else {
                                    st.book.variables.insert(a1, a2);
                                }
                                st.book.dirty = true;
                                if st.book.variables.is_empty() {
                                    String::new()
                                } else {
                                    serde_json::to_string(&st.book.variables).unwrap_or_default()
                                }
                            }
                            "bookGetVar" => st.book.variables.get(&a1).cloned().unwrap_or_default(),
                            "getLoginInfo" => {
                                if !st.initial_login_info.is_empty() {
                                    serde_json::to_string(&st.initial_login_info).unwrap_or_else(|_| "{}".into())
                                } else if let Some(db) = &db_ref {
                                    let info = db.get_source_login_state(&sid).map(|r| r.login_info).unwrap_or_default();
                                    serde_json::to_string(&info).unwrap_or_else(|_| "{}".into())
                                } else {
                                    "{}".into()
                                }
                            }
                            "putLoginInfo" => {
                                if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&a1) {
                                    st.initial_login_info.extend(map.clone());
                                    if let Some(db) = &db_ref {
                                        let _ = db.save_source_login_info(&sid, st.initial_login_info.clone());
                                    }
                                    "true".into()
                                } else {
                                    "false".into()
                                }
                            }
                            "removeLoginInfo" => {
                                st.initial_login_info.clear();
                                if let Some(db) = &db_ref {
                                    let _ = db.remove_source_login_info(&sid);
                                }
                                "true".into()
                            }
                            "getLoginHeader" => db_ref
                                .as_ref()
                                .and_then(|db| db.get_source_login_state(&sid).ok())
                                .and_then(|r| r.login_header)
                                .unwrap_or_default(),
                            "putLoginHeader" => {
                                if let Some(db) = &db_ref {
                                    let _ = db.save_source_login_header(&sid, Some(a1));
                                }
                                "true".into()
                            }
                            "removeLoginHeader" => {
                                if let Some(db) = &db_ref {
                                    let _ = db.save_source_login_header(&sid, None);
                                }
                                "true".into()
                            }
                            "getVariable" => db_ref
                                .as_ref()
                                .and_then(|db| db.get_source_login_state(&sid).ok())
                                .and_then(|r| r.source_variable)
                                .unwrap_or_default(),
                            "setVariable" => {
                                if let Some(db) = &db_ref {
                                    let _ = db.save_source_variable(&sid, Some(a1.clone()));
                                }
                                a1
                            }
                            "sourceGet" => db_ref
                                .as_ref()
                                .and_then(|db| db.get_source_kv(&sid, &a1).ok().flatten())
                                .unwrap_or_else(|| "__LEGADO_UNDEF__".into()),
                            "sourcePut" => {
                                if let Some(db) = &db_ref {
                                    let val = if a2 == "__LEGADO_UNDEF__" { None } else { Some(a2.clone()) };
                                    let _ = db.save_source_kv(&sid, &a1, val);
                                }
                                a2
                            }
                            "getCookie" => db_ref
                                .as_ref()
                                .map(|db| db.get_source_cookie(&sid, &a1))
                                .unwrap_or_default(),
                            "setCookie" => {
                                if let Some(db) = &db_ref {
                                    let _ = db.set_source_cookie(&sid, &a1, &a2);
                                }
                                a2
                            }
                            "removeCookie" => {
                                if let Some(db) = &db_ref {
                                    let _ = db.remove_source_cookie(&sid, &a1);
                                }
                                "true".into()
                            }
                            _ => String::new(),
                        }
                    },
                )
                .map_err(|e| e.to_string())?;
                globals.set("__host_op", func).map_err(|e| e.to_string())?;
            }

            // Inject bindings + initial state JSON
            let init_payload = serde_json::json!({
                "bindings": Value::Object(bindings.clone()),
                "sourceId": resolved_source_id,
                "sourceName": if exec_ctx.source_name.is_empty() { &resolved_source_id } else { &exec_ctx.source_name },
                "sourceComment": exec_ctx.source_comment,
                "webviewUa": WEBVIEW_UA,
                "book": {
                    "type": exec_ctx.book.numeric_type(),
                    "name": exec_ctx.book.name,
                    "author": exec_ctx.book.author,
                    "bookUrl": exec_ctx.book.book_url,
                    "tocUrl": exec_ctx.book.toc_url,
                    "kind": exec_ctx.book.kind,
                    "durChapterIndex": exec_ctx.chapter_index,
                    "durChapterTitle": exec_ctx.chapter_title,
                    "variable": if exec_ctx.book.variables.is_empty() { String::new() } else { serde_json::to_string(&exec_ctx.book.variables).unwrap_or_default() },
                    "variableMap": exec_ctx.book.variables,
                },
                "chapter": {
                    "index": exec_ctx.chapter_index,
                    "title": exec_ctx.chapter_title,
                    "url": exec_ctx.chapter_url,
                    "start": 0,
                    "end": 0,
                },
            });
            globals
                .set("__LEGADO_INIT__", serde_json::to_string(&init_payload).unwrap())
                .map_err(|e| e.to_string())?;

            // Evaluate bootstrap prelude
            ctx.eval::<(), _>(JS_BOOTSTRAP_PRELUDE)
                .map_err(|e| format_js_error(&ctx, e))?;

            let mk_sloppy = || {
                let mut o = EvalOptions::default();
                o.strict = false;
                o
            };

            // Evaluate jsLib separately first (swallow errors into last_error)
            if !exec_ctx.js_lib.trim().is_empty() {
                if let Err(e) = ctx.eval_with_options::<(), _>(exec_ctx.js_lib.as_str(), mk_sloppy()) {
                    let msg = format_js_error(&ctx, e);
                    shared_ctx.lock().last_error = Some(msg);
                }
            }

            // Evaluate rule script in non-strict mode (Android Rhino parity for bare variable assignments)
            let executable = if has_top_level_return(stripped) {
                format!("(function(){{\n{stripped}\n}})()")
            } else {
                stripped.to_string()
            };

            let val: rquickjs::Value = ctx
                .eval_with_options(executable.as_str(), mk_sloppy())
                .map_err(|e| format_js_error(&ctx, e))?;

            let out = js_value_to_opt_string(&ctx, val).or_else(|| {
                let res_val: rquickjs::Value = globals.get("result").ok()?;
                js_value_to_opt_string(&ctx, res_val)
            });
            Ok(out)
        });

        let final_ctx = shared_ctx.lock().clone();
        *exec_ctx = final_ctx;

        match eval_result {
            Ok(opt) => {
                *self.last_error.lock() = None;
                opt
            }
            Err(err) => {
                *self.last_error.lock() = Some(err.clone());
                exec_ctx.last_error = Some(err);
                None
            }
        }
    }
}

const JS_BOOTSTRAP_PRELUDE: &str = r#"
(function() {
  const init = JSON.parse(__LEGADO_INIT__);
  delete globalThis.__LEGADO_INIT__;

  function defHidden(obj, key, fn) {
    Object.defineProperty(obj, key, { value: fn, enumerable: false, configurable: true, writable: true });
  }
  function wrapElement(outerHtml) {
    const h = String(outerHtml || '');
    const obj = {};
    defHidden(obj, 'toString', function() { return h; });
    defHidden(obj, 'valueOf', function() { return h; });
    defHidden(obj, 'outerHtml', function() { return h; });
    defHidden(obj, 'html', function() { return __host_dom_html(h); });
    defHidden(obj, 'text', function() { return __host_dom_text(h); });
    defHidden(obj, 'ownText', function() { return __host_dom_text(h); });
    defHidden(obj, 'attr', function(k) { return __host_dom_attr(h, String(k || '')); });
    defHidden(obj, 'select', function(css) {
      let arr = [];
      try { arr = JSON.parse(__host_dom_select(h, String(css || ''))); } catch (_) {}
      return wrapElements(arr);
    });
    return obj;
  }
  function wrapElements(htmlArr) {
    const list = (Array.isArray(htmlArr) ? htmlArr : []).map(wrapElement);
    defHidden(list, 'toString', function() { return list.map(function(e) { return e.toString(); }).join('\n'); });
    defHidden(list, 'outerHtml', function() { return list.toString(); });
    defHidden(list, 'html', function() { return list.map(function(e) { return e.html(); }).join('\n'); });
    defHidden(list, 'text', function() { return list.map(function(e) { return e.text(); }).filter(Boolean).join(' ').trim(); });
    defHidden(list, 'attr', function(k) { return list.length ? list[0].attr(k) : ''; });
    defHidden(list, 'first', function() { return list.length ? list[0] : null; });
    defHidden(list, 'eq', function(i) { return list[i] ? wrapElements([list[i].toString()]) : wrapElements([]); });
    defHidden(list, 'size', function() { return list.length; });
    defHidden(list, 'select', function(css) {
      const merged = [];
      const q = String(css || '');
      for (let i = 0; i < list.length; i++) {
        try {
          const sub = JSON.parse(__host_dom_select(list[i].toString(), q));
          for (let j = 0; j < sub.length; j++) merged.push(sub[j]);
        } catch (_) {}
      }
      return wrapElements(merged);
    });
    return list;
  }

  for (const [k, v] of Object.entries(init.bindings || {})) {
    if (k === '__legado_elements' && Array.isArray(v)) {
      const wrapped = wrapElements(v);
      globalThis.result = wrapped;
      globalThis.$ = wrapped;
    } else {
      globalThis[k] = v;
    }
  }

  globalThis.JavaImporter = function() {
    return { importClass: function(){}, importPackage: function(){} };
  };

  function toHeaderObj(h) {
    if (!h) return {};
    if (typeof h === 'string') {
      try { return JSON.parse(h); } catch (_) { return {}; }
    }
    if (typeof h === 'object') return h;
    return {};
  }

  function toJsonStr(v) {
    if (typeof v === 'string') return v;
    try { return JSON.stringify(v || {}); } catch (_) { return '{}'; }
  }

  const startBrowserStub = function(url, title) {
    __host_op('openUrl', String(url || ''), String(title || ''));
    return { url: String(url || ''), body: '' };
  };
  const reRenderStub = function() { __host_op('reRenderUi', '', ''); };

  globalThis.java = {
    ajax: function(url) { return __host_fetch(String(url || '')); },
    connect: function(url) { return __host_fetch(String(url || '')); },
    post: function(url, body, headers) {
      const opts = { method: 'POST', body: body == null ? '' : String(body), headers: toHeaderObj(headers) };
      return __host_fetch(String(url || '') + ',' + JSON.stringify(opts));
    },
    get: function(arg0, headers) {
      const s = String(arg0 || '');
      if (/^https?:\/\//i.test(s)) {
        const opts = { method: 'GET', headers: toHeaderObj(headers) };
        return __host_fetch(s + ',' + JSON.stringify(opts));
      }
      const v = __host_session_get(s);
      return v === null || v === undefined ? undefined : v;
    },
    put: function(k, v) { return __host_session_put(String(k), v == null ? '' : String(v)); },
    toast: function(msg) { __host_op('toast', msg == null ? '' : String(msg), ''); },
    longToast: function(msg) { __host_op('toast', msg == null ? '' : String(msg), ''); },
    log: function() {},
    startBrowser: startBrowserStub,
    startBrowserAwait: startBrowserStub,
    openWeb: startBrowserStub,
    showBrowser: startBrowserStub,
    showReadingBrowser: startBrowserStub,
    startBrowserDp: startBrowserStub,
    getWebViewUA: function() { return init.webviewUa; },
    copyText: function(t) { __host_op('copyText', t == null ? '' : String(t), ''); },
    upLoginData: function(d) { __host_op('upLoginData', toJsonStr(d), ''); },
    reLoginView: reRenderStub,
    reUiView: reRenderStub,
    refreshExplore: reRenderStub,
    refreshBookInfo: reRenderStub,
    refreshBookToc: reRenderStub,
    refreshContent: reRenderStub,
    base64Decode: function(s) { return __host_b64d(s == null ? '' : String(s)); },
    base64Encode: function(s) { return __host_b64e(s == null ? '' : String(s)); },
    hexDecodeToString: function(s) { return __host_hexd(s == null ? '' : String(s)); },
    hexEncodeToString: function(s) { return __host_hexe(s == null ? '' : String(s)); },
    md5Encode: function(s) { return __host_md5(s == null ? '' : String(s)); },
    md5: function(s) { return __host_md5(s == null ? '' : String(s)); },
    md5Encode16: function(s) { return __host_md5(s == null ? '' : String(s)).substring(8, 24); },
    randomUUID: function() { return __host_uuid(); },
    aesBase64DecodeToString: function(b64, key, trans, iv) {
      return __host_crypto('decrypt', String(b64 || ''), String(key || ''), trans ? String(trans) : 'AES/CBC/PKCS5Padding', iv ? String(iv) : '');
    },
    aesDecodeToString: function(b64, key, trans, iv) {
      return __host_crypto('decrypt', String(b64 || ''), String(key || ''), trans ? String(trans) : 'AES/CBC/PKCS5Padding', iv ? String(iv) : '');
    },
    aesBase64Decode: function(b64, key, trans, iv) {
      return __host_crypto('decrypt', String(b64 || ''), String(key || ''), trans ? String(trans) : 'AES/CBC/PKCS5Padding', iv ? String(iv) : '');
    },
    aesBase64EncodeToString: function(plain, key, trans, iv) {
      return __host_crypto('encrypt', String(plain || ''), String(key || ''), trans ? String(trans) : 'AES/CBC/PKCS5Padding', iv ? String(iv) : '');
    },
    createSymmetricCrypto: function(trans, key, iv) {
      const t = trans ? String(trans) : 'AES/CBC/PKCS5Padding';
      const k = String(key || '');
      const v = iv ? String(iv) : '';
      return {
        encrypt: function(plain) { return __host_crypto('encrypt', String(plain || ''), k, t, v); },
        decrypt: function(b64) { return __host_crypto('decrypt', String(b64 || ''), k, t, v); },
      };
    },
    deviceID: function() { return 'legado-headless-client-001'; },
    androidId: function() { return 'legado-headless-client-001'; },
    timeFormat: function(ts) {
      let n = Date.now();
      if (ts instanceof Date) n = ts.getTime();
      else if (typeof ts === 'number' && !isNaN(ts)) n = ts;
      else if (typeof ts === 'string' && ts.trim() !== '' && !isNaN(Number(ts))) n = Number(ts);
      return __host_time_format(n);
    },
    getString: function(rule) {
      const doc = typeof globalThis.src === 'string' ? globalThis.src : (typeof globalThis.result === 'string' ? globalThis.result : '');
      return __host_node_extract(doc, String(rule || ''));
    },
    getElements: function(rule) {
      const doc = typeof globalThis.src === 'string' ? globalThis.src : (typeof globalThis.result === 'string' ? globalThis.result : '');
      const raw = __host_node_extract(doc, String(rule || ''));
      return raw ? raw.split('\n').map(s => s.trim()).filter(Boolean) : [];
    },
    getElement: function(rule) { return globalThis.java.getElements(rule); },
    toNumChapter: function(s) { return __host_to_num_chapter(s == null ? '' : String(s)); },
    t2s: function(s) { return __host_t2s(s == null ? '' : String(s)); },
    encodeURI: function(s) { return encodeURIComponent(s == null ? '' : String(s)); },
  };

  if (init.sourceId) {
    globalThis.source = {
      bookSourceUrl: init.sourceId,
      key: init.sourceId,
      bookSourceName: init.sourceName,
      bookSourceComment: init.sourceComment,
      getKey: function() { return init.sourceId; },
      getLoginInfo: function() { return __host_op('getLoginInfo', '', ''); },
      getLoginInfoMap: function() {
        try { return JSON.parse(__host_op('getLoginInfo', '', '')); } catch (_) { return {}; }
      },
      putLoginInfo: function(info) { return __host_op('putLoginInfo', toJsonStr(info), '') === 'true'; },
      removeLoginInfo: function() { __host_op('removeLoginInfo', '', ''); return true; },
      getLoginHeader: function() { return __host_op('getLoginHeader', '', ''); },
      getLoginHeaderMap: function() {
        try { const s = __host_op('getLoginHeader', '', ''); return s ? JSON.parse(s) : {}; } catch (_) { return {}; }
      },
      putLoginHeader: function(h) { __host_op('putLoginHeader', toJsonStr(h), ''); return true; },
      removeLoginHeader: function() { __host_op('removeLoginHeader', '', ''); return true; },
      getVariable: function() { return __host_op('getVariable', '', ''); },
      setVariable: function(v) { return __host_op('setVariable', v == null ? '' : String(v), ''); },
      put: function(k, v) {
        const val = v === null || v === undefined ? '__LEGADO_UNDEF__' : String(v);
        __host_op('sourcePut', String(k), val);
        return v;
      },
      get: function(k) {
        const r = __host_op('sourceGet', String(k), '');
        return r === '__LEGADO_UNDEF__' ? undefined : r;
      },
    };

    globalThis.cookie = {
      getCookie: function(url) { return __host_op('getCookie', String(url || ''), ''); },
      setCookie: function(url, c) { return __host_op('setCookie', String(url || ''), String(c || '')); },
      replaceCookie: function(url, c) { return __host_op('setCookie', String(url || ''), String(c || '')); },
      setWebCookie: function(url, c) { return __host_op('setCookie', String(url || ''), String(c || '')); },
      removeCookie: function(url) { __host_op('removeCookie', String(url || ''), ''); return true; },
      getKey: function(url, key) {
        const raw = __host_op('getCookie', String(url || ''), '');
        for (const part of raw.split(';')) {
          const idx = part.indexOf('=');
          if (idx > 0 && part.slice(0, idx).trim() === String(key)) return part.slice(idx + 1).trim();
        }
        return '';
      },
      mapToCookie: function(m) {
        if (!m || typeof m !== 'object') return '';
        return Object.entries(m).map(([k, v]) => k + '=' + v).join('; ');
      },
    };
  }

  const b = init.book || {};
  globalThis.book = {
    type: b.type || 0,
    name: b.name || '',
    author: b.author || '',
    bookUrl: b.bookUrl || '',
    tocUrl: b.tocUrl || '',
    kind: b.kind || '',
    durChapterIndex: b.durChapterIndex || 0,
    durChapterTitle: b.durChapterTitle || '',
    order: 0,
    readConfig: {},
    variable: b.variable || '',
    variableMap: Object.assign({}, b.variableMap || {}),
    getVariable: function(k) { return __host_op('bookGetVar', String(k), ''); },
    putVariable: function(k, v) {
      const ks = String(k);
      if (v === null || v === undefined) {
        this.variable = __host_op('bookPutVar', ks, '__LEGADO_UNDEF__');
        delete this.variableMap[ks];
      } else {
        const vs = String(v);
        this.variable = __host_op('bookPutVar', ks, vs);
        this.variableMap[ks] = vs;
      }
      return this.variable;
    },
    setVariable: function(k, v) {
      return this.putVariable(k, v == null ? '' : String(v));
    },
    setUseReplaceRule: function() {},
  };

  globalThis.chapter = init.chapter || { index: 0, title: '', url: '', start: 0, end: 0 };
})();
"#;

fn js_value_to_opt_string<'js>(ctx: &rquickjs::Ctx<'js>, val: rquickjs::Value<'js>) -> Option<String> {
    if val.is_null() || val.is_undefined() {
        return None;
    }
    if let Some(s) = val.as_string() {
        return s.to_string().ok();
    }
    if let Some(b) = val.as_bool() {
        return Some(b.to_string());
    }
    if let Some(i) = val.as_int() {
        return Some(i.to_string());
    }
    if let Some(f) = val.as_float() {
        if f.fract() == 0.0 && f.abs() < 1e15 {
            return Some((f as i64).to_string());
        }
        return Some(f.to_string());
    }
    ctx.json_stringify(val)
        .ok()
        .flatten()
        .and_then(|s| s.to_string().ok())
}

fn format_js_error<'js>(ctx: &rquickjs::Ctx<'js>, err: rquickjs::Error) -> String {
    if let rquickjs::Error::Exception = err {
        let exc = ctx.catch();
        if let Some(obj) = exc.as_object() {
            let msg: String = obj.get("message").unwrap_or_default();
            let name: String = obj.get("name").unwrap_or_else(|_| "Error".into());
            if !msg.is_empty() {
                return format!("{name}: {msg}");
            }
        }
        if let Some(s) = js_value_to_opt_string(ctx, exc) {
            return s;
        }
    }
    err.to_string()
}

pub fn strip_js_prefix(raw: &str) -> &str {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("@js:").or_else(|| t.strip_prefix("@JS:")) {
        return rest.trim();
    }
    if let Some(rest) = t.strip_prefix("js:").or_else(|| t.strip_prefix("JS:")) {
        return rest.trim();
    }
    if t.starts_with("<js>") && t.ends_with("</js>") {
        return t[4..t.len() - 5].trim();
    }
    t
}

pub fn has_top_level_return(script: &str) -> bool {
    let bytes = script.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0i32;

    while i < len {
        let b = bytes[i];
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' { i += 1; }
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(len);
            continue;
        }
        // Quoted strings
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => { depth += 1; i += 1; }
            b')' | b']' | b'}' => { depth = (depth - 1).max(0); i += 1; }
            _ => {
                if depth == 0 && bytes[i..].starts_with(b"return") {
                    let prev_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
                    let next_idx = i + 6;
                    let next_ok = next_idx >= len || !is_ident_byte(bytes[next_idx]);
                    if prev_ok && next_ok {
                        return true;
                    }
                }
                i += 1;
            }
        }
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn md5_hex(s: &str) -> String {
    let mut h = Md5::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}

fn b64_decode_bytes(s: &str) -> Result<Vec<u8>, String> {
    let t: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&t)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&t))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&t))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&t))
        .map_err(|e| format!("base64 decode error: {e}"))
}

fn b64_decode_utf8(s: &str) -> String {
    b64_decode_bytes(s)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn hex_decode_utf8(input: &str) -> String {
    let cleaned = input.trim().strip_prefix("0x").or_else(|| input.trim().strip_prefix("0X")).unwrap_or(input.trim());
    if cleaned.is_empty() || cleaned.len() % 2 != 0 || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return input.to_string();
    }
    hex::decode(cleaned)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_else(|_| input.to_string())
}

fn format_millis(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn crypto_key_bytes(alg: &str, s: &str) -> Vec<u8> {
    let trimmed = s.trim();
    if alg.starts_with("AES")
        && matches!(trimmed.len(), 32 | 48 | 64)
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        if let Ok(b) = hex::decode(trimmed) {
            return b;
        }
    }
    s.as_bytes().to_vec()
}

fn fit_len(mut bytes: Vec<u8>, target: usize) -> Vec<u8> {
    bytes.resize(target, 0);
    bytes
}

fn run_enc<E: BlockEncryptMut>(enc: E, no_pad: bool, data: &[u8], block: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; data.len() + block];
    buf[..data.len()].copy_from_slice(data);
    let out = if no_pad {
        enc.encrypt_padded_mut::<NoPadding>(&mut buf, data.len())
            .map_err(|e| format!("encrypt failed: {e:?}"))?
    } else {
        enc.encrypt_padded_mut::<Pkcs7>(&mut buf, data.len())
            .map_err(|e| format!("encrypt failed: {e:?}"))?
    };
    Ok(out.to_vec())
}

fn run_dec<D: BlockDecryptMut>(dec: D, no_pad: bool, ct: &[u8]) -> Result<Vec<u8>, String> {
    let mut buf = ct.to_vec();
    let out = if no_pad {
        dec.decrypt_padded_mut::<NoPadding>(&mut buf)
            .map_err(|e| format!("decrypt failed: {e:?}"))?
    } else {
        dec.decrypt_padded_mut::<Pkcs7>(&mut buf)
            .map_err(|e| format!("decrypt failed: {e:?}"))?
    };
    Ok(out.to_vec())
}

fn symmetric_encrypt(plain: &str, key: &str, transformation: &str, iv: &str) -> Result<String, String> {
    let parts: Vec<&str> = transformation.split('/').collect();
    let alg = parts.first().copied().unwrap_or("AES").to_ascii_uppercase();
    let mode = parts.get(1).copied().unwrap_or("CBC").to_ascii_uppercase();
    let pad = parts.get(2).copied().unwrap_or("PKCS5Padding").to_ascii_uppercase();
    let no_pad = pad.contains("NOPADDING");
    let key_bytes = crypto_key_bytes(&alg, key);
    let iv_bytes = crypto_key_bytes(&alg, iv);
    let data = plain.as_bytes();

    let out = if alg == "DES" {
        let k = fit_len(key_bytes, 8);
        if mode == "ECB" {
            run_enc(ecb::Encryptor::<Des>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, data, 8)?
        } else {
            let v = fit_len(iv_bytes, 8);
            run_enc(cbc::Encryptor::<Des>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, data, 8)?
        }
    } else {
        let v = fit_len(iv_bytes, 16);
        match key_bytes.len() {
            0..=16 => {
                let k = fit_len(key_bytes, 16);
                if mode == "ECB" {
                    run_enc(ecb::Encryptor::<Aes128>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, data, 16)?
                } else {
                    run_enc(cbc::Encryptor::<Aes128>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, data, 16)?
                }
            }
            17..=24 => {
                let k = fit_len(key_bytes, 24);
                if mode == "ECB" {
                    run_enc(ecb::Encryptor::<Aes192>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, data, 16)?
                } else {
                    run_enc(cbc::Encryptor::<Aes192>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, data, 16)?
                }
            }
            _ => {
                let k = fit_len(key_bytes, 32);
                if mode == "ECB" {
                    run_enc(ecb::Encryptor::<Aes256>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, data, 16)?
                } else {
                    run_enc(cbc::Encryptor::<Aes256>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, data, 16)?
                }
            }
        }
    };
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

fn symmetric_decrypt(b64: &str, key: &str, transformation: &str, iv: &str) -> Result<String, String> {
    let ct = b64_decode_bytes(b64)?;
    let parts: Vec<&str> = transformation.split('/').collect();
    let alg = parts.first().copied().unwrap_or("AES").to_ascii_uppercase();
    let mode = parts.get(1).copied().unwrap_or("CBC").to_ascii_uppercase();
    let pad = parts.get(2).copied().unwrap_or("PKCS5Padding").to_ascii_uppercase();
    let no_pad = pad.contains("NOPADDING");
    let key_bytes = crypto_key_bytes(&alg, key);
    let iv_bytes = crypto_key_bytes(&alg, iv);

    let pt = if alg == "DES" {
        let k = fit_len(key_bytes, 8);
        if mode == "ECB" {
            run_dec(ecb::Decryptor::<Des>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, &ct)?
        } else {
            let v = fit_len(iv_bytes, 8);
            run_dec(cbc::Decryptor::<Des>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, &ct)?
        }
    } else {
        let v = fit_len(iv_bytes, 16);
        match key_bytes.len() {
            0..=16 => {
                let k = fit_len(key_bytes, 16);
                if mode == "ECB" {
                    run_dec(ecb::Decryptor::<Aes128>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, &ct)?
                } else {
                    run_dec(cbc::Decryptor::<Aes128>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, &ct)?
                }
            }
            17..=24 => {
                let k = fit_len(key_bytes, 24);
                if mode == "ECB" {
                    run_dec(ecb::Decryptor::<Aes192>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, &ct)?
                } else {
                    run_dec(cbc::Decryptor::<Aes192>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, &ct)?
                }
            }
            _ => {
                let k = fit_len(key_bytes, 32);
                if mode == "ECB" {
                    run_dec(ecb::Decryptor::<Aes256>::new_from_slice(&k).map_err(|e| e.to_string())?, no_pad, &ct)?
                } else {
                    run_dec(cbc::Decryptor::<Aes256>::new_from_slices(&k, &v).map_err(|e| e.to_string())?, no_pad, &ct)?
                }
            }
        }
    };
    Ok(String::from_utf8_lossy(&pt).into_owned())
}

pub fn to_num_chapter(s: &str) -> String {
    static DIGIT_RE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"\d+").unwrap());
    if let Some(m) = DIGIT_RE.find(s) {
        return m.as_str().to_string();
    }
    let mut total = 0i32;
    let mut cur = 0i32;
    let mut seen = false;
    for ch in s.chars() {
        match ch {
            '零' | '〇' => { seen = true; }
            '一' => { cur = 1; seen = true; }
            '二' | '两' => { cur = 2; seen = true; }
            '三' => { cur = 3; seen = true; }
            '四' => { cur = 4; seen = true; }
            '五' => { cur = 5; seen = true; }
            '六' => { cur = 6; seen = true; }
            '七' => { cur = 7; seen = true; }
            '八' => { cur = 8; seen = true; }
            '九' => { cur = 9; seen = true; }
            '十' => { total += if cur == 0 { 10 } else { cur * 10 }; cur = 0; seen = true; }
            '百' => { total += if cur == 0 { 100 } else { cur * 100 }; cur = 0; seen = true; }
            _ => {}
        }
    }
    if seen {
        (total + cur).to_string()
    } else {
        s.to_string()
    }
}

pub fn traditional_to_simplified(input: &str) -> String {
    const MAP: &[(char, char)] = &[
        ('書', '书'), ('說', '说'), ('話', '话'), ('語', '语'), ('讀', '读'), ('請', '请'),
        ('誰', '谁'), ('課', '课'), ('謝', '谢'), ('讓', '让'), ('議', '议'), ('記', '记'),
        ('許', '许'), ('設', '设'), ('訪', '访'), ('證', '证'), ('評', '评'), ('識', '识'),
        ('訴', '诉'), ('詞', '词'), ('譯', '译'), ('試', '试'), ('詩', '诗'), ('誠', '诚'),
        ('詳', '详'), ('談', '谈'), ('論', '论'), ('講', '讲'), ('變', '变'), ('頭', '头'),
        ('題', '题'), ('類', '类'), ('顏', '颜'), ('風', '风'), ('飛', '飞'), ('飯', '饭'),
        ('飲', '饮'), ('館', '馆'), ('馬', '马'), ('駕', '驾'), ('驗', '验'), ('體', '体'),
        ('高', '高'), ('魚', '鱼'), ('鳥', '鸟'), ('鳴', '鸣'), ('點', '点'), ('齊', '齐'),
        ('龍', '龙'), ('龜', '龟'), ('國', '国'), ('圖', '图'), ('團', '团'), ('園', '园'),
        ('圍', '围'), ('圓', '圆'), ('場', '场'), ('塊', '块'), ('報', '报'), ('壓', '压'),
        ('壞', '坏'), ('聲', '声'), ('處', '处'), ('備', '备'), ('複', '复'), ('夢', '梦'),
        ('夠', '够'), ('學', '学'), ('實', '实'), ('審', '审'), ('寫', '写'), ('寬', '宽'),
        ('寶', '宝'), ('專', '专'), ('對', '对'), ('導', '导'), ('層', '层'), ('歲', '岁'),
        ('島', '岛'), ('師', '师'), ('帶', '带'), ('幫', '帮'), ('廣', '广'), ('莊', '庄'),
        ('慶', '庆'), ('應', '应'), ('廢', '废'), ('開', '开'), ('異', '异'), ('張', '张'),
        ('強', '强'), ('彈', '弹'), ('歸', '归'), ('當', '当'), ('錄', '录'), ('從', '从'),
        ('復', '复'), ('後', '后'), ('徵', '征'), ('徹', '彻'), ('態', '态'), ('總', '总'),
        ('戀', '恋'), ('愛', '爱'), ('感', '感'), ('願', '愿'), ('戲', '戏'), ('戰', '战'),
        ('戶', '户'), ('執', '执'), ('擴', '扩'), ('掃', '扫'), ('揚', '扬'), ('換', '换'),
        ('揮', '挥'), ('損', '损'), ('據', '据'), ('擬', '拟'), ('擔', '担'), ('擇', '择'),
        ('擊', '击'), ('擁', '拥'), ('撥', '拨'), ('數', '数'), ('斷', '断'), ('無', '无'),
        ('時', '时'), ('書', '书'), ('會', '会'), ('東', '东'), ('條', '条'), ('來', '来'),
        ('極', '极'), ('構', '构'), ('標', '标'), ('模', '模'), ('樣', '样'), ('權', '权'),
        ('機', '机'), ('歡', '欢'), ('歲', '岁'), ('歷', '历'), ('殘', '残'), ('氣', '气'),
        ('漢', '汉'), ('決', '决'), ('沒', '没'), ('溫', '温'), ('滅', '灭'), ('滿', '满'),
        ('漢', '汉'), ('漫', '漫'), ('畫', '画'), ('無', '无'), ('為', '为'), ('熱', '热'),
        ('燈', '灯'), ('營', '营'), ('愛', '爱'), ('狀', '状'), ('獨', '独'), ('獄', '狱'),
        ('獸', '兽'), ('獻', '献'), ('現', '现'), ('環', '环'), ('產', '产'), ('當', '当'),
        ('發', '发'), ('盡', '尽'), ('監', '监'), ('盤', '盘'), ('眾', '众'), ('睜', '睁'),
        ('碼', '码'), ('確', '确'), ('禮', '礼'), ('離', '离'), ('種', '种'), ('稱', '称'),
        ('穩', '稳'), ('窮', '穷'), ('競', '竞'), ('筆', '笔'), ('節', '节'), ('範', '范'),
        ('簡', '简'), ('糧', '粮'), ('紅', '红'), ('級', '级'), ('紀', '纪'), ('約', '约'),
        ('紙', '纸'), ('細', '细'), ('終', '终'), ('組', '组'), ('結', '结'), ('給', '给'),
        ('統', '统'), ('經', '经'), ('綠', '绿'), ('網', '网'), ('緊', '紧'), ('線', '线'),
        ('練', '练'), ('編', '编'), ('緣', '缘'), ('總', '总'), ('續', '续'), ('羅', '罗'),
        ('義', '义'), ('習', '习'), ('聯', '联'), ('聽', '听'), ('職', '职'), ('臉', '脸'),
        ('與', '与'), ('興', '兴'), ('舉', '举'), ('舊', '旧'), ('萬', '万'), ('葉', '叶'),
        ('著', '著'), ('裝', '装'), ('裏', '里'), ('補', '补'), ('製', '制'), ('複', '复'),
        ('見', '见'), ('規', '规'), ('視', '视'), ('覺', '觉'), ('覽', '览'), ('觀', '观'),
        ('觸', '触'), ('計', '计'), ('訊', '讯'), ('討', '讨'), ('訓', '训'), ('記', '记'),
        ('貝', '贝'), ('負', '负'), ('財', '财'), ('責', '责'), ('貨', '货'), ('質', '质'),
        ('買', '买'), ('費', '费'), ('貼', '贴'), ('貴', '贵'), ('賀', '贺'), ('資', '资'),
        ('賞', '赏'), ('賠', '赔'), ('賦', '赋'), ('贊', '赞'), ('贏', '赢'), ('車', '车'),
        ('軍', '军'), ('軟', '软'), ('較', '较'), ('載', '载'), ('輕', '轻'), ('輪', '轮'),
        ('轉', '转'), ('辦', '办'), ('達', '达'), ('違', '违'), ('遠', '远'), ('適', '适'),
        ('選', '选'), ('遺', '遗'), ('還', '还'), ('邊', '边'), ('邏', '逻'), ('鄉', '乡'),
        ('醫', '医'), ('釋', '释'), ('裏', '里'), ('量', '量'), ('金', '金'), ('針', '针'),
        ('鐵', '铁'), ('銀', '银'), ('錯', '错'), ('錢', '钱'), ('錦', '锦'), ('鎮', '镇'),
        ('鏡', '镜'), ('長', '长'), ('門', '门'), ('閃', '闪'), ('閉', '闭'), ('問', '问'),
        ('間', '间'), ('聞', '闻'), ('閱', '阅'), ('關', '关'), ('陣', '阵'), ('陰', '阴'),
        ('陳', '陈'), ('陸', '陆'), ('陽', '阳'), ('隊', '队'), ('階', '阶'), ('際', '际'),
        ('隨', '随'), ('隱', '隐'), ('隻', '只'), ('雙', '双'), ('雜', '杂'), ('雞', '鸡'),
        ('離', '离'), ('難', '难'), ('雲', '云'), ('電', '电'), ('靈', '灵'), ('靜', '静'),
        ('響', '响'), ('頁', '页'), ('頂', '顶'), ('項', '项'), ('順', '顺'), ('須', '须'),
        ('預', '预'), ('領', '领'), ('頻', '频'), ('顆', '颗'), ('額', '额'), ('願', '愿'),
        ('顧', '顾'), ('顯', '显'), ('嗎', '吗'), ('麼', '么'), ('這', '这'), ('個', '个'),
        ('們', '们'), ('來', '来'), ('過', '过'), ('經', '经'), ('動', '动'), ('種', '种'),
    ];
    input
        .chars()
        .map(|c| MAP.iter().find(|(t, _)| *t == c).map(|(_, s)| *s).unwrap_or(c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quickjs_sandbox_bridges_crypto_book_vars_and_top_level_return() {
        let sb = JsSandbox::default();
        let mut ctx = JsExecutionContext::default();
        ctx.js_lib = "function greet(x) { return 'hi:' + x; }".into();
        let mut bindings = Map::new();
        bindings.insert("result".into(), Value::String("world".into()));

        let out = sb.eval(
            r#"
            const enc = java.aesBase64EncodeToString(greet(result), "1234567890123456", "AES/CBC/PKCS5Padding", "1234567890123456");
            const dec = java.aesBase64DecodeToString(enc, "1234567890123456", "AES/CBC/PKCS5Padding", "1234567890123456");
            book.putVariable("custom", "voiceA");
            java.toast("ok");
            return dec + "|" + java.md5Encode16("abc") + "|" + java.toNumChapter("第二十三章") + "|" + book.getVariable("custom");
            "#,
            &bindings,
            &mut ctx,
        );
        assert_eq!(out.as_deref(), Some("hi:world|3cd24fb0d6963f7d|23|voiceA"));
        assert!(ctx.book.dirty);
        assert_eq!(ctx.book.variables.get("custom").map(String::as_str), Some("voiceA"));
        assert_eq!(ctx.toast_messages, vec!["ok"]);
    }
}

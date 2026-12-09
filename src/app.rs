use crate::auth::AuthService;
use crate::config::{
    ServerConfig, AUDIO_GC_INTERVAL_SECS, COVER_SELF_HEAL_INTERVAL_SECS,
    COVER_SELF_HEAL_START_DELAY_SECS, IMAGE_GC_INTERVAL_SECS,
};
use crate::db::Database;
use crate::rule_runner::RuleRunner;
use crate::services::backup::{BackupService, BookProgressSync};
use crate::services::cover_cache::{migrate_cache_layout, CoverBackfillService, CoverCache};
use crate::services::imports::NetworkImportService;
use crate::services::page_cache::PageCacheService;
use crate::services::media_cache::{
    AudioCacheService, AudioPrefetchService, AutoCacheScheduler, BookCacheService,
    ImageCacheService, MangaPrefetchService,
};
use crate::services::tts::{EdgeTtsService, HttpTtsService, TtsSessionService};
use crate::services::webdav::WebDavService;
use crate::services::webview_proxy::WebViewProxyService;
use axum::Router;
use std::fs;
use std::time::Duration;

#[derive(Clone)]
pub struct AppState {
    pub config: ServerConfig,
    pub db: Database,
    pub auth: AuthService,
    pub runner: RuleRunner,
    pub cover_cache: CoverCache,
    pub cover_backfill: CoverBackfillService,
    pub image_cache: ImageCacheService,
    pub audio_cache: AudioCacheService,
    pub book_cache: BookCacheService,
    pub manga_prefetch: MangaPrefetchService,
    pub audio_prefetch: AudioPrefetchService,
    pub auto_cache: AutoCacheScheduler,
    pub tts: TtsSessionService,
    pub webdav: WebDavService,
    pub backup: BackupService,
    pub progress_sync: BookProgressSync,
    pub imports: NetworkImportService,
    pub webview: WebViewProxyService,
}

impl AppState {
    pub fn initialize(config: ServerConfig) -> Result<Self, String> {
        let _ = fs::create_dir_all(&config.local_books_dir);
        let _ = fs::create_dir_all(&config.webdav_dir);
        let _ = fs::create_dir_all(&config.cover_cache_dir);
        let _ = fs::create_dir_all(&config.comic_cache_dir);
        let _ = fs::create_dir_all(&config.illustration_cache_dir);
        let _ = fs::create_dir_all(&config.audio_cache_dir);

        let db = Database::open(&config.database_path).map_err(|e| e.to_string())?;
        db.initialize(config.initial_admin_password.as_deref())
            .map_err(|e| e.to_string())?;

        migrate_cache_layout(
            &db,
            &config.comic_cache_dir,
            &config.illustration_cache_dir,
            &config.audio_cache_dir,
            &config.cover_cache_dir,
        );

        let auth = AuthService::new(db.clone(), config.secure_cookies)
            .with_trusted_proxy_secret(config.trusted_proxy_secret.clone());
        let page_cache = PageCacheService::new(
            Some(config.page_cache_dir.clone()),
            config.page_cache_quota_bytes,
            config.page_cache_ttl_secs,
        );
        let runner = RuleRunner::new(db.clone(), config.default_headers.clone())
            .with_webview_fetch_cmd(config.webview_fetch_cmd.clone())
            .with_page_cache(page_cache);
        let cover_cache = CoverCache::new(config.cover_cache_dir.clone(), db.clone())
            .with_quota_bytes(config.cover_cache_quota_bytes);
        let cover_backfill = CoverBackfillService::new(db.clone(), cover_cache.clone(), runner.clone());
        let image_cache = ImageCacheService::new(
            db.clone(),
            config.comic_cache_dir.clone(),
            config.illustration_cache_dir.clone(),
            config.image_cache_quota_bytes,
            config.max_global_image_fetches,
            config.manga_gc_enabled,
        );
        let audio_cache = AudioCacheService::new(
            db.clone(),
            config.audio_cache_dir.clone(),
            config.audio_cache_quota_bytes,
            config.max_global_audio_fetches,
            config.audio_gc_enabled,
        );
        let book_cache = BookCacheService::new(db.clone(), runner.clone(), image_cache.clone());
        let manga_prefetch = MangaPrefetchService::new(
            db.clone(),
            runner.clone(),
            image_cache.clone(),
            config.manga_prefetch_enabled,
        );
        let audio_prefetch = AudioPrefetchService::new(
            db.clone(),
            runner.clone(),
            audio_cache.clone(),
            config.audio_prefetch_enabled,
        );
        let auto_cache = AutoCacheScheduler::new(
            db.clone(),
            book_cache.clone(),
            manga_prefetch.clone(),
            audio_prefetch.clone(),
        );
        let edge_tts = EdgeTtsService::new();
        let http_tts = HttpTtsService::new(runner.sandbox());
        let tts = TtsSessionService::new(db.clone(), edge_tts, http_tts);
        let webdav = WebDavService::new(config.webdav_dir.clone());
        let backup = BackupService::new(db.clone(), webdav.clone(), cover_backfill.clone());
        let progress_sync = BookProgressSync::new(db.clone(), webdav.clone());
        let imports = NetworkImportService::new(db.clone());
        let webview = WebViewProxyService::new(db.clone());

        Ok(Self {
            config,
            db,
            auth,
            runner,
            cover_cache,
            cover_backfill,
            image_cache,
            audio_cache,
            book_cache,
            manga_prefetch,
            audio_prefetch,
            auto_cache,
            tts,
            webdav,
            backup,
            progress_sync,
            imports,
            webview,
        })
    }

    pub fn spawn_background_jobs(&self) {
        self.book_cache.start_resume_pending();
        self.auto_cache.spawn_background();
        self.backup.spawn_scheduler();
        self.imports.spawn_subscription_scheduler();

        // Image GC background timer
        if self.config.manga_gc_enabled {
            let ic = self.image_cache.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(IMAGE_GC_INTERVAL_SECS));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let n = ic.run_gc(false);
                    if n > 0 { tracing::info!("[gc] evicted {n} manga images"); }
                }
            });
        }

        // Audio GC background timer
        if self.config.audio_gc_enabled {
            let ac = self.audio_cache.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(AUDIO_GC_INTERVAL_SECS));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let n = ac.run_gc(false);
                    if n > 0 { tracing::info!("[gc] evicted {n} audio tracks"); }
                }
            });
        }

        // Page & Cover proxy cache GC timer
        {
            let pc = self.runner.page_cache.clone();
            let cc = self.cover_cache.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(IMAGE_GC_INTERVAL_SECS));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let np = pc.run_gc(false);
                    let nc = cc.run_gc(false);
                    if np > 0 || nc > 0 {
                        tracing::info!("[gc] evicted {np} cached pages, {nc} proxy covers");
                    }
                }
            });
        }

        // Cover self-heal timer
        if self.config.cover_self_heal_enabled {
            let cb = self.cover_backfill.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(COVER_SELF_HEAL_START_DELAY_SECS)).await;
                let mut interval = tokio::time::interval(Duration::from_secs(COVER_SELF_HEAL_INTERVAL_SECS));
                loop {
                    interval.tick().await;
                    let r = cb.run_self_heal_round(20).await;
                    if r.refreshed > 0 {
                        tracing::info!("[cover-self-heal] healed {} covers", r.refreshed);
                    }
                }
            });
        }
    }

    pub fn router(&self) -> Router {
        crate::routes::build_router(self.clone())
    }
}

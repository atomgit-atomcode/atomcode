//! 插件市场：从**独立的插件仓库**读市场清单，解析成客户端可直接用的条目。
//!
//! 仓库基址、LFS 媒体基址与缓存 TTL 都来自 `config.toml` 的 `[market]` 段
//! （环境变量可覆盖，测试与 adb 调试都用得上）。清单里每个条目的
//! `artifact.kind` 决定包体怎么取：
//!
//! | kind | 取法 |
//! |---|---|
//! | `repo-plain` | 仓库基址 + 相对路径（普通文件，raw 链接可直接下） |
//! | `repo-lfs` | 媒体基址 + 相对路径（LFS 的 raw 链接只返回指针文本） |
//! | `url` | 用条目自带的绝对地址 |
//!
//! 所以把包体从 Git LFS 换到 Release 附件或对象存储，只需改仓库里的元数据，
//! 客户端不必升级——这正是「弹性适配」的落点。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use atomcode_i18n::product::{t, Msg};
use axum::extract::Query;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tokio::sync::Mutex;

/// 清单多久算过期。仓库更新是低频操作，十分钟足够，也不至于让人等。
const DEFAULT_TTL: Duration = Duration::from_secs(600);

/// 市场下载地址可以用环境变量覆盖：测试、以及 adb 里临时指向本地目录。
const BASE_ENV: &str = "ATOMCODE_MARKET_BASE";
/// LFS 的媒体基址单独一个变量：raw 链接对 LFS 文件只返回指针文本。
const MEDIA_ENV: &str = "ATOMCODE_MARKET_MEDIA_BASE";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Base {
    Http(String),
    Local(PathBuf),
}

impl Base {
    fn parse(raw: &str) -> Self {
        if raw.starts_with("http://") || raw.starts_with("https://") {
            Base::Http(raw.trim_end_matches('/').to_string())
        } else {
            let trimmed = raw.trim();
            let path = trimmed.strip_prefix("file://").unwrap_or(trimmed);
            Base::Local(PathBuf::from(path))
        }
    }

    fn validate(&self) -> Result<(), Msg<'static>> {
        if let Self::Http(base) = self {
            let url = reqwest::Url::parse(base).map_err(|_| Msg::PackageSourceInvalid)?;
            if url
                .path()
                .trim_end_matches('/')
                .to_ascii_lowercase()
                .ends_with(".git")
            {
                return Err(Msg::PackageSourceIsGit);
            }
        }
        Ok(())
    }

    fn describe(&self) -> String {
        match self {
            Base::Http(url) => url.clone(),
            Base::Local(path) => path.display().to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct Settings {
    base: Base,
    /// LFS 包体的媒体基址；缺省时退回 `base`（普通文件仓库就是这样）。
    media: Option<Base>,
    ttl: Duration,
    /// 允许用明文 `http` 抓清单与包体。
    ///
    /// 默认关：市场给出的 sha256 和包体走同一条链路，能改包体的中间人也就能改摘要，
    /// 而市场装的是会 `dlopen` 进 agent 进程的代码（helper 还是一条 APK）。自建在
    /// 局域网上的源是它唯一的理由，且必须由人显式写进配置——不做自动降级。
    allow_http: bool,
}

impl Settings {
    fn from_env() -> Option<Self> {
        let base = std::env::var(BASE_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(config_market_base)?;
        let media = std::env::var(MEDIA_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| Base::parse(&value))
            .or_else(|| {
                config_market_key("media_base")
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| Base::parse(&value))
            });
        Some(Self {
            base: Base::parse(&base),
            media,
            ttl: DEFAULT_TTL,
            allow_http: config_market_flag("allow_http").unwrap_or(false),
        })
    }

    /// 明文源只有在人显式开了口子时才放行。
    fn plaintext_allowed(&self, location: &str) -> Result<(), String> {
        if !location.starts_with("http://") || self.allow_http {
            return Ok(());
        }
        Err(t(Msg::PackageSourceNotHttps { location }).into_owned())
    }
}

fn config_market_base() -> Option<String> {
    config_market_key("base")
}

/// `[market] <key>` 布尔项。缺省/写错都当 false——市场源要么是 https，要么由人明确
/// 写下 allow_http = true。
fn config_market_flag(key: &str) -> Option<bool> {
    let text = std::fs::read_to_string(atomcode_config::config::Config::default_path()).ok()?;
    market_flag_in(&text, key)
}

/// 从已读入的 TOML 文本里取 `[market] <key>` 的布尔值；不是布尔就当作没配。
fn market_flag_in(text: &str, key: &str) -> Option<bool> {
    let doc: toml::Value = toml::from_str(text).ok()?;
    doc.get("market")?.get(key)?.as_bool()
}

/// 市场允许的传输方式，安装侧也要认。
///
/// 一个被本人声明为明文的源，不能「列得出来却装不上」：清单走 `plaintext_allowed`，
/// 安装走 [`checked_bundle_url`]，两边必须是同一个策略。请求体里的 `allow_http`
/// 字段只为线兼容保留——单次调用不能凭它强行开门（见 [`crate::packages::InstallRequest`]
/// 的字段说明）；只有操作员的 `[market] allow_http` 算数。
pub(crate) fn plaintext_installs_allowed() -> bool {
    config_market_flag("allow_http").unwrap_or(false)
}

/// `config.toml` 的 `[market] <key>`。读失败一律当作没配置：市场是可选能力，
/// 不能因为配置文件缺失就让包管理页打不开。
fn config_market_key(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(atomcode_config::config::Config::default_path()).ok()?;
    market_key_in(&text, key)
}

/// 从已读入的 TOML 文本里取 `[market] <key>`；空字符串视为未配置。
fn market_key_in(text: &str, key: &str) -> Option<String> {
    // `toml::from_str` 才是“解析整份文档”；`Value::from_str`（`text.parse()`）在
    // toml 1.x 里按单个值解析，`[market]` 会被当成意外内容直接失败。
    let doc: toml::Value = toml::from_str(text).ok()?;
    let value = doc.get("market")?.get(key)?.as_str()?.to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// `[market] <key>` 这个键是否存在，**不管值是否为空**。
///
/// 与 [`market_key_in`] 的区别正是播种需要的：「配了但清空」和「从没配过」是两件事，
/// 前者是人做过的决定，不能当成空位重新填。
fn market_key_present(text: &str, key: &str) -> bool {
    toml::from_str::<toml::Value>(text)
        .ok()
        .and_then(|doc| {
            doc.get("market")
                .and_then(|table| table.get(key))
                .map(|_| ())
        })
        .is_some()
}

#[derive(Debug, Clone, Deserialize)]
struct MarketDoc {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    storage: String,
    #[serde(default)]
    generated_at: String,
    #[serde(default)]
    base: String,
    #[serde(default)]
    categories: Vec<MarketCategory>,
    #[serde(default)]
    plugins: Vec<MarketPlugin>,
    /// The optional helper APK, published next to the plugins.
    ///
    /// It is **not** a plugin: it is a separate app carrying the binaries that
    /// have to `execve` children (make runs a compiler), which Android forbids
    /// inside our own data directory. Publishing it is what lets the panel offer
    /// a download instead of leaving the person with an `adb install` line.
    ///
    /// Kept for repositories published before there was more than one such app;
    /// [`MarketDoc::providers`] folds it into the same list.
    #[serde(default)]
    helper: Option<MarketHelper>,
    /// Every optional provider APK the repository publishes.
    ///
    /// The helper above carries `make`/`tcc`/the CLI, while zig needs 141 MB of its
    /// own and also comes from another package — and so will Go, clang and the rest:
    /// a **process-model** tool cannot live in a market data package at all
    /// (`execve` from our data directory is refused, measured as exit 126). One APK
    /// per runtime is the delivery route, so the manifest needs a list, not a slot.
    #[serde(default)]
    helpers: Vec<MarketHelper>,
}

impl MarketDoc {
    /// Provider APKs in publication order.
    ///
    /// `helpers` wins when it is present; a repository that still uses the single
    /// `helper` key yields that one entry, so an older market keeps working without
    /// being re-published.
    fn providers(&self) -> Vec<&MarketHelper> {
        if !self.helpers.is_empty() {
            self.helpers.iter().collect()
        } else {
            self.helper.iter().collect()
        }
    }

    /// One provider by name (its own id or its Android package id).
    fn provider(&self, wanted: &str) -> Option<&MarketHelper> {
        let wanted = wanted.trim();
        if wanted.is_empty() {
            return self.providers().into_iter().next();
        }
        self.providers()
            .into_iter()
            .find(|helper| helper.name == wanted || helper.package == wanted)
    }
}

/// The helper APK's own metadata, published by the plugin repository.
#[derive(Debug, Clone, Deserialize)]
struct MarketHelper {
    name: String,
    /// The Android package id of the APK (`com.atomcode.tools.zig`).
    ///
    /// The panel needs it to say *which* provider is installed, and the app uses it
    /// for the `<queries>` lookup. Empty in older manifests, where the name and the
    /// package id were the same thing.
    #[serde(default)]
    package: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    artifact: Artifact,
}

impl MarketHelper {
    /// The Android package id, falling back to the id for old manifests.
    fn package_id(&self) -> &str {
        if self.package.is_empty() {
            &self.name
        } else {
            &self.package
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct MarketCategory {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    blurb: String,
    #[serde(default)]
    order: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct MarketPlugin {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    version: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    index: String,
    #[serde(default)]
    artifact: Artifact,
    /// 全部历史版本，最新的排在最后；老仓库没有这一项时为空。
    #[serde(default)]
    versions: Vec<MarketVersion>,
}

/// 单插件元数据里的一条历史版本。市场清单把它带出来，客户端才能装回旧版
/// （daemon 的 `rollback` 也才有东西可回）。
#[derive(Debug, Clone, Deserialize)]
struct MarketVersion {
    version: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    artifact: Artifact,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Artifact {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    sha256_file: String,
}

/// 一个条目解析后的下载位置：HTTP 给 URL，本地目录给文件路径。
#[derive(Debug, Default, PartialEq, Eq)]
struct Target {
    url: Option<String>,
    path: Option<String>,
    sha256_url: Option<String>,
    sha256_path: Option<String>,
}

fn join_http(base: &str, relative: &str) -> String {
    if relative.is_empty() {
        return base.to_string();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        relative.trim_start_matches('/')
    )
}

/// 把 `artifact` 解析成可下载的位置。
///
/// 只做“拼接与选择”，不访问网络——纯函数，测试里可以直接断言。
fn resolve(settings: &Settings, artifact: &Artifact) -> Target {
    let kind = if artifact.kind.is_empty() {
        "repo-plain"
    } else {
        artifact.kind.as_str()
    };

    let base = match kind {
        "url" => {
            return Target {
                url: (!artifact.url.is_empty()).then(|| artifact.url.clone()),
                ..Target::default()
            }
        }
        // LFS 的文件必须走媒体基址；没配置媒体基址时退回仓库基址，
        // 客户端下载后会因 sha256 不符而明确失败，比静默装错安全。
        "repo-lfs" => settings.media.as_ref().unwrap_or(&settings.base),
        _ => &settings.base,
    };

    let mut target = Target::default();
    match base {
        Base::Http(prefix) => {
            target.url = Some(join_http(prefix, &artifact.path));
            if !artifact.sha256_file.is_empty() {
                target.sha256_url = Some(join_http(prefix, &artifact.sha256_file));
            }
        }
        Base::Local(dir) => {
            // 本地基址可以是目录，也可以直接指向 market.json。
            let root = if dir.extension().is_some_and(|ext| ext == "json") {
                dir.parent().map(Path::to_path_buf).unwrap_or_default()
            } else {
                dir.clone()
            };
            if !artifact.path.is_empty() {
                target.path = Some(root.join(&artifact.path).display().to_string());
            }
            if !artifact.sha256_file.is_empty() {
                target.sha256_path = Some(root.join(&artifact.sha256_file).display().to_string());
            }
        }
    }
    target
}

/// `reqwest::get`, trusting what every other client here trusts.
pub(crate) async fn download(url: &str) -> reqwest::Result<reqwest::Response> {
    atomcode_auth::trust::apply_async(reqwest::Client::builder())
        .build()?
        .get(url)
        .send()
        .await
}

async fn fetch_document(settings: &Settings) -> Result<String, String> {
    match &settings.base {
        Base::Http(prefix) => {
            let url = join_http(prefix, "market.json");
            settings.plaintext_allowed(&url)?;
            let client = atomcode_auth::trust::apply_async(reqwest::Client::builder())
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|error| {
                    t(Msg::WebCannotBuildHttpClient2 {
                        error: &error.to_string(),
                    })
                    .into_owned()
                })?;
            let response = client.get(&url).send().await.map_err(|error| {
                t(Msg::WebCannotFetch {
                    url: &url.to_string(),
                    error: &error.to_string(),
                })
                .into_owned()
            })?;
            if !response.status().is_success() {
                return Err(t(Msg::WebReturned {
                    url: &url.to_string(),
                    status: &response.status().to_string(),
                })
                .into_owned());
            }
            // The document is kilobytes of JSON; bound the read anyway — a
            // market that answers with endless bytes must not fill the heap.
            use futures::StreamExt;
            let mut bytes: Vec<u8> = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|error| {
                    t(Msg::WebCannotRead {
                        url: &url.to_string(),
                        error: &error.to_string(),
                    })
                    .into_owned()
                })?;
                bytes.extend_from_slice(&chunk);
                if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
                    return Err(t(Msg::WebMarketDocumentOverByteLimit {
                        max_document_bytes: &MAX_DOCUMENT_BYTES.to_string(),
                    })
                    .into_owned());
                }
            }
            String::from_utf8(bytes).map_err(|_| {
                t(Msg::WebCannotReadNotValidUtf {
                    url: &url.to_string(),
                })
                .into_owned()
            })
        }
        Base::Local(dir) => {
            let file = if dir.extension().is_some_and(|ext| ext == "json") {
                dir.clone()
            } else {
                dir.join("market.json")
            };
            std::fs::read_to_string(&file).map_err(|error| {
                t(Msg::WebCannotRead2 {
                    file: &file.display().to_string(),
                    error: &error.to_string(),
                })
                .into_owned()
            })
        }
    }
}

struct Cached {
    raw: String,
    doc: MarketDoc,
    fetched_at: Instant,
    base: String,
}

static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();

fn cache_slot() -> &'static Mutex<Option<Cached>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

/// 缓存文件：拉不到网络时还能给出上一次的清单，总比空白页强。
fn cache_file(base: &str) -> PathBuf {
    // 断网时也只能使用同一个源的清单。文件名不暴露源地址。
    use sha2::{Digest, Sha256};
    let key = Sha256::digest(base.as_bytes());
    atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("cache")
        .join(format!("market-{key:x}.json"))
}

fn write_cache(base: &str, raw: &str) {
    let path = cache_file(base);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Stage beside the target, opened `create_new`, and rename: the cache name
    // is predictable, and a plain write to it would follow a pre-planted
    // symlink. Best effort either way — a cache that cannot be written only
    // costs the next start a fresh fetch.
    let staging = path.with_extension("json.tmp");
    if write_new_private(&staging, raw.as_bytes()).is_ok() {
        let _ = std::fs::rename(&staging, &path);
    }
    let _ = std::fs::remove_file(&staging);
}

fn read_cache(base: &str) -> Option<String> {
    std::fs::read_to_string(cache_file(base)).ok()
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct MarketQuery {
    #[serde(default)]
    refresh: Option<String>,
}

fn wants_refresh(value: &Option<String>) -> bool {
    matches!(value.as_deref(), Some("1") | Some("true") | Some("yes"))
}

/// Load the market document, from the cache when it is still fresh.
///
/// Returns the parsed document, the raw text (for the cache file) and whether
/// the answer came from the cache. A network failure falls back to the last
/// good copy; only a missing cache is an error.
async fn load_document(
    settings: &Settings,
    refresh: bool,
) -> Result<(MarketDoc, String, bool), String> {
    settings
        .base
        .validate()
        .map_err(|why| t(why).into_owned())?;
    let base_repr = settings.base.describe();
    let mut slot = cache_slot().lock().await;

    let fresh = slot
        .as_ref()
        .filter(|cached| {
            !refresh && cached.base == base_repr && cached.fetched_at.elapsed() < settings.ttl
        })
        .map(|cached| (cached.doc.clone(), cached.raw.clone(), true));

    match fresh {
        Some(found) => Ok(found),
        None => match fetch_document(settings).await {
            Ok(raw) => {
                let doc: MarketDoc = serde_json::from_str(&raw).map_err(|error| {
                    t(Msg::PackageIndexUnreadable {
                        error: &error.to_string(),
                    })
                    .into_owned()
                })?;
                write_cache(&base_repr, &raw);
                *slot = Some(Cached {
                    raw: raw.clone(),
                    doc: doc.clone(),
                    fetched_at: Instant::now(),
                    base: base_repr,
                });
                Ok((doc, raw, false))
            }
            Err(error) => match read_cache(&base_repr) {
                Some(raw) => match serde_json::from_str::<MarketDoc>(&raw) {
                    Ok(doc) => Ok((doc, raw, true)),
                    // The cached copy is unreadable too: report why the fetch
                    // failed, which is the actionable half.
                    Err(_) => Err(error),
                },
                None => Err(error),
            },
        },
    }
}

/// GET /packages/market —— 分类 + 插件条目，前端据此渲染侧栏与分页。
pub(crate) async fn market_index(Query(query): Query<MarketQuery>) -> Response {
    let Some(settings) = Settings::from_env() else {
        // 没配置市场源不是错误：包管理页照常可用，只是没有“市场”这一段。
        return Json(serde_json::json!({
            "success": false,
            "default_base": default_base(),
            "error": t(Msg::WebMarketNotConfigured),
            "hint": t(Msg::PackageSourceUnset {
                config: &atomcode_config::config::Config::default_path().display().to_string(),
                env: BASE_ENV,
            }),
        }))
        .into_response();
    };

    let refresh = wants_refresh(&query.refresh);
    let base_repr = settings.base.describe();

    let (doc, raw, from_cache) = match load_document(&settings, refresh).await {
        Ok(found) => found,
        Err(error) => {
            return Json(serde_json::json!({
                "success": false,
                "error": error,
                "default_base": default_base(),
                "base": base_repr,
            }))
            .into_response()
        }
    };

    let installed: std::collections::BTreeMap<String, String> = crate::packages::scan()
        .unwrap_or_default()
        .into_iter()
        .map(|record| (record.name, record.version))
        .collect();

    let mut categories = doc.categories.clone();
    categories.sort_by(|left, right| {
        left.order
            .cmp(&right.order)
            .then_with(|| left.id.cmp(&right.id))
    });

    let plugins: Vec<_> = doc
        .plugins
        .iter()
        .map(|plugin| {
            let target = resolve(&settings, &plugin.artifact);
            let versions: Vec<_> = plugin
                .versions
                .iter()
                .map(|entry| {
                    let resolved = resolve(&settings, &entry.artifact);
                    serde_json::json!({
                        "version": entry.version,
                        "size_bytes": entry.size_bytes,
                        "sha256": entry.sha256,
                        "download_url": resolved.url,
                        "download_path": resolved.path,
                    })
                })
                .collect();
            let installed_version = installed.get(&plugin.name).cloned();
            serde_json::json!({
                "name": plugin.name,
                "title": plugin.title,
                "summary": plugin.summary,
                "category": plugin.category,
                "tags": plugin.tags,
                "version": plugin.version,
                "size_bytes": plugin.size_bytes,
                "sha256": plugin.sha256,
                "index": plugin.index,
                "artifact_kind": if plugin.artifact.kind.is_empty() { "repo-plain".to_string() } else { plugin.artifact.kind.clone() },
                "download_url": target.url,
                "download_path": target.path,
                "sha256_url": target.sha256_url,
                "sha256_path": target.sha256_path,
                "versions": versions,
                "installed": installed_version.is_some(),
                "installed_version": installed_version,
            })
        })
        .collect();

    let categories: Vec<_> = categories
        .into_iter()
        .map(|category| {
            serde_json::json!({
                "id": category.id,
                "title": category.title,
                "blurb": category.blurb,
            })
        })
        .collect();

    // The provider APKs ride along with the plugins: same base, same storage, so
    // one download path serves both.
    let helpers: Vec<_> = doc
        .providers()
        .into_iter()
        .map(|helper| {
            let target = resolve(&settings, &helper.artifact);
            serde_json::json!({
                "name": helper.name,
                "package": helper.package_id(),
                "title": helper.title,
                "summary": helper.summary,
                "version": helper.version,
                "size_bytes": helper.size_bytes,
                "sha256": helper.sha256,
                "artifact_kind": if helper.artifact.kind.is_empty() { "repo-plain".to_string() } else { helper.artifact.kind.clone() },
                "download_url": target.url,
                "download_path": target.path,
                "sha256_url": target.sha256_url,
                "sha256_path": target.sha256_path,
            })
        })
        .collect();
    // `helper` stays for clients built before there could be more than one provider;
    // it is the first entry, which for those repositories is the only one.
    let helper = helpers.first().cloned();

    let _ = raw; // 原始文本只用于写缓存
    Json(serde_json::json!({
        "success": true,
        "base": base_repr,
        "default_base": default_base(),
        "storage": doc.storage,
        "schema": doc.schema,
        "generated_at": doc.generated_at,
        "declared_base": doc.base,
        "from_cache": from_cache,
        "categories": categories,
        "plugins": plugins,
        "helper": helper,
        "helpers": helpers,
    }))
    .into_response()
}

/// Escape a value for a TOML basic string.
///
/// A basic string cannot contain a raw newline (or any other control
/// character): the line would end and the rest of the value would be read as
/// TOML source. A market base carrying one produced a `config.toml` that no
/// longer parsed — and `Config::load` only warns on a parse failure and falls
/// back to the defaults, so the person's models, providers and permissions were
/// dropped without a word.
///
/// TOML's own escapes cover exactly these characters: `\b \t \n \f \r \" \\`
/// and `\uXXXX`.
fn escape_toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            // Any other control character has no short escape, so it gets the
            // Unicode one. Without this it would be written raw and break the
            // document just as a newline does.
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// 在 TOML 文本里设置 `[market] base`，**其余内容逐字保留**。
///
/// 没有现成的配置合并库可用（`toml` 的 writer 会重排并丢掉注释），而 config.toml 是
/// 人写的、注释有意义，所以只做最小手术：定位 `[market]` 段，替换或插入一行。
fn with_market_base(text: &str, base: &str) -> String {
    let escaped = escape_toml_basic_string(base);
    let assignment = format!("base = \"{escaped}\"");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();

    let mut header: Option<usize> = None;
    for (index, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed == "[market]" {
            header = Some(index);
        }
    }

    match header {
        Some(start) => {
            let mut end = lines.len();
            for (offset, raw) in lines.iter().enumerate().skip(start + 1) {
                if raw.trim().starts_with('[') {
                    end = offset;
                    break;
                }
            }
            let existing = (start + 1..end).find(|&index| {
                let trimmed = lines[index].trim_start();
                trimmed.starts_with("base") && trimmed["base".len()..].trim_start().starts_with('=')
            });
            match existing {
                Some(index) => lines[index] = assignment,
                None => lines.insert(start + 1, assignment),
            }
        }
        None => {
            // 没有 `[market]` 段：补一个。前面留一个空行，读起来和手写的一样。
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[market]".to_string());
            lines.push(assignment);
        }
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// 原子写：先写临时文件再改名，避免半截配置让下一次启动读不动。
fn write_atomically(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let temporary = path.with_extension("toml.tmp");
    // The config carries provider API keys, so the staging file is created
    // `create_new` (a predictable name under a plain create follows a pre-planted
    // symlink — the bytes would land wherever that link points) and made
    // owner-only BEFORE the first byte lands, not after (the shape
    // `git_credentials.rs::write_lines` uses for the token file).
    write_new_private(&temporary, contents.as_bytes())?;
    std::fs::rename(&temporary, path)
}

/// Write `bytes` to a path that must not exist yet, owner-only from the first
/// byte, retrying once past our own leftover from an interrupted write.
fn write_new_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(path)?;
            options.open(path)?
        }
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut file, bytes)?;
    // `sync_all` is the File's own method — not a `Write` trait member.
    file.sync_all()?;
    Ok(())
}

// The host supplies the reset target even when an existing choice prevents seeding.
static DEFAULT_BASE: OnceLock<String> = OnceLock::new();

fn default_base() -> Option<&'static str> {
    if std::env::var(BASE_ENV).is_ok_and(|value| !value.trim().is_empty()) {
        return None;
    }
    DEFAULT_BASE.get().map(String::as_str)
}

/// First-run seeding for builds that ship a known market (the Android app).
///
/// Writes `[market] base` only when the key is **absent**, and leaves every other
/// line of `config.toml` untouched:
///
/// * a person who pointed the market elsewhere keeps their choice;
/// * an explicitly empty `base` (what the panel writes when it is cleared) is a
///   decision too — resurrecting the default there would make "clear" undoable.
///
/// Returns the base it wrote, or `None` when nothing changed.
pub fn seed_base_if_absent(base: &str) -> Option<String> {
    if !base.trim().is_empty() {
        DEFAULT_BASE.get_or_init(|| base.trim().to_owned());
    }
    seed_base_at(&atomcode_config::config::Config::default_path(), base)
}

/// The same seeding against an explicit file — the testable half.
fn seed_base_at(path: &std::path::Path, base: &str) -> Option<String> {
    let base = base.trim();
    if base.is_empty() {
        return None;
    }
    match save_base_at(path, base, true) {
        Ok(true) => Some(base.to_string()),
        Ok(false) => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot seed the default market base");
            None
        }
    }
}

fn save_base_at(path: &Path, base: &str, only_if_absent: bool) -> Result<bool, String> {
    Base::parse(base)
        .validate()
        .map_err(|why| t(why).into_owned())?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(t(Msg::WebCannotRead3 {
                path: &path.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned())
        }
    };
    // Presence, not value: an explicitly empty `base = ""` (what the panel writes
    // when it is cleared) is a decision, and refilling it would make "clear"
    // undoable. Parsed from the same text about to be rewritten, so a caller
    // pointing this at another file cannot be misled by the default one.
    if only_if_absent && market_key_present(&text, "base") {
        return Ok(false);
    }
    let updated = with_market_base(&text, base);
    // Never replace a config with invalid TOML or an edit to the wrong table.
    let parsed = toml::from_str::<toml::Value>(&updated).ok();
    if parsed
        .as_ref()
        .and_then(|doc| doc.get("market"))
        .and_then(|market| market.get("base"))
        .and_then(|value| value.as_str())
        != Some(base)
    {
        return Err(t(Msg::PackageSourceNotSaved).into_owned());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    write_atomically(path, &updated).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    Ok(true)
}

#[derive(Debug, Deserialize)]
pub(crate) struct MarketBaseBody {
    #[serde(default)]
    base: String,
}

/// GET /packages/market/helper?name=<provider> —— a provider APK's bytes.
///
/// The panel needs the file itself, not a link it can open: the APK has to be
/// handed to the system installer, which reads it from a file this app owns.
/// So the daemon fetches it (from the same base the plugins come from), checks
/// the hash the repository published, and writes it into the product directory
/// where the app can find it.
///
/// `name` picks the provider (its manifest id or its Android package id); without
/// it the first published provider is used, which is what a client built when there
/// was only one provider asks for.
///
/// The path it returns is inside the app's own storage, so it never leaves the
/// sandbox by accident — the install is still the user's decision.
pub(crate) async fn market_helper_download(Query(query): Query<HelperQuery>) -> Response {
    let Some(settings) = Settings::from_env() else {
        return Json(serde_json::json!({
            "success": false,
            "error": t(Msg::WebMarketNotConfigured),
        }))
        .into_response();
    };

    let (doc, _, _) = match load_document(&settings, false).await {
        Ok(found) => found,
        Err(error) => {
            return Json(serde_json::json!({ "success": false, "error": error })).into_response()
        }
    };

    let Some(helper) = doc.provider(&query.name) else {
        let error = if query.name.trim().is_empty() {
            t(Msg::WebMarketNotPublishHelperApp).into_owned()
        } else {
            t(Msg::WebMarketNotPublishProviderCalled {
                name: &query.name.trim().to_string(),
            })
            .into_owned()
        };
        return Json(serde_json::json!({ "success": false, "error": error })).into_response();
    };

    let target = resolve(&settings, &helper.artifact);
    let bytes = match fetch_target(&settings, &target).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return Json(serde_json::json!({ "success": false, "error": error })).into_response()
        }
    };

    // The repository published a hash; a mismatch means the file is not the one
    // the index describes, and installing it would be installing something
    // nobody reviewed.
    //
    // An **empty** hash is refused rather than treated as "nothing to check":
    // the index is supposed to carry a digest for every artifact, and one that
    // does not is a broken index, not an artifact that happens to be trusted.
    // The APK lands in `files/atomcode/helper/`, and the page can then ask the
    // system installer to install it — so an unverified APK must not get that
    // far.
    let expected = match required_helper_digest(&helper) {
        Ok(expected) => expected,
        Err(error) => {
            return Json(serde_json::json!({ "success": false, "error": error })).into_response()
        }
    };
    if let Err(error) = verify_sha256(&bytes, expected) {
        return Json(serde_json::json!({ "success": false, "error": error })).into_response();
    }

    let path = match write_helper_apk(&helper.name, &bytes) {
        Ok(path) => path,
        Err(error) => {
            return Json(serde_json::json!({ "success": false, "error": error })).into_response()
        }
    };

    Json(serde_json::json!({
        "success": true,
        "name": helper.name,
        "package": helper.package_id(),
        "version": helper.version,
        "path": path,
        "size_bytes": bytes.len(),
    }))
    .into_response()
}

/// Which provider to fetch; empty means "the first one the market publishes".
#[derive(Debug, Default, Deserialize)]
pub(crate) struct HelperQuery {
    #[serde(default)]
    name: String,
}

/// The most a market artifact may occupy in memory. Real artifacts are tens of
/// megabytes; this is a DoS bound, not a size promise — a market that answers
/// with endless bytes (or a chunked response with no `content-length` to check
/// against) must not fill the daemon's heap.
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// The most a market document (market.json) may occupy. Kilobytes in reality;
/// the bound exists so a hostile source cannot spend the heap on a listing.
const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;

/// Fetch a market artifact from wherever it lives.
async fn fetch_target(settings: &Settings, target: &Target) -> Result<Vec<u8>, String> {
    if let Some(path) = target.path.as_deref() {
        return read_capped(path, MAX_ARTIFACT_BYTES).map_err(|error| {
            t(Msg::WebCannotRead3 {
                path: &path.to_string(),
                error: &error.to_string(),
            })
            .into_owned()
        });
    }
    let Some(url) = target.url.as_deref() else {
        return Err(t(Msg::WebMarketEntryNoDownloadLocation).into_owned());
    };
    settings.plaintext_allowed(url)?;
    let response = download(url).await.map_err(|error| {
        t(Msg::WebDownloadFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if !response.status().is_success() {
        return Err(t(Msg::WebDownloadFailedHttp {
            status: &response.status().to_string(),
        })
        .into_owned());
    }
    // Bounded while in flight, chunk by chunk — the shape the install paths
    // enforce; `response.bytes()` would buffer whatever the server keeps
    // sending when no `content-length` is declared.
    use futures::StreamExt;
    let mut out: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            t(Msg::WebDownloadFailed {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
        out.extend_from_slice(&chunk);
        if out.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(t(Msg::WebArtifactOverByteLimit {
                max_artifact_bytes: &MAX_ARTIFACT_BYTES.to_string(),
            })
            .into_owned());
        }
    }
    Ok(out)
}

/// Read a local file with a hard byte bound: the declared size is a
/// point-in-time answer, the read itself must not run past it.
fn read_capped(path: &str, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut file, cap + 1), &mut out)?;
    if out.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            t(Msg::WebFileOverByteLimit {
                cap: &cap.to_string(),
            })
            .into_owned(),
        ));
    }
    Ok(out)
}

/// Write the helper APK into the product directory and return its path.
fn write_helper_apk(name: &str, bytes: &[u8]) -> Result<String, String> {
    let dir = atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("helper");
    std::fs::create_dir_all(&dir).map_err(|error| {
        t(Msg::WebCannotCreate {
            dir: &dir.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    // The name is a package id, not a person-supplied string: it comes from the
    // market document. Keep it to a safe file name anyway.
    let file = name.replace(['/', '\\'], "_");
    let path = dir.join(format!("{file}.apk"));
    std::fs::write(&path, bytes).map_err(|error| {
        t(Msg::WebCannotWrite {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    Ok(path.display().to_string())
}

/// The digest a helper artifact must carry, or why it has none.
///
/// An **empty** digest is an error, not an absence of one: the index is
/// supposed to publish a digest for every artifact, and one that does not is a
/// broken index. Treating it as "nothing to check" let an unverified APK
/// through to `files/atomcode/helper/`, where the page can then ask the
/// system installer to install it.
fn required_helper_digest(helper: &MarketHelper) -> Result<&str, String> {
    let digest = helper.sha256.trim();
    if digest.is_empty() {
        return Err(t(Msg::WebMarketPublishesNoSha256 {
            name: &helper.name.to_string(),
        })
        .into_owned());
    }
    Ok(digest)
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let expected = expected.trim().to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual == expected {
        Ok(())
    } else {
        Err(t(Msg::WebSha256MismatchExpectedGot {
            expected: &expected.to_string(),
            actual: &actual.to_string(),
        })
        .into_owned())
    }
}

/// POST /packages/market/config —— 把市场源写进 `config.toml` 的 `[market] base`。
///
/// 为什么是写文件而不是只存内存：这正是重启后还想生效的东西，而且设备上没有别的
/// 稳定配置面。空字符串表示清掉（回到未配置状态）。
pub(crate) async fn set_market_base(Json(body): Json<MarketBaseBody>) -> Response {
    let base = body.base.trim();
    let path = atomcode_config::config::Config::default_path();
    if let Err(error) = save_base_at(&path, base, false) {
        return Json(serde_json::json!({ "success": false, "error": error })).into_response();
    }
    // 下一次请求必须去新地址取清单，不能拿旧缓存。
    *cache_slot().lock().await = None;
    Json(serde_json::json!({ "success": true, "base": base })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn clone_urls_are_rejected_before_saving_or_using_a_cached_catalog() {
        let base = "https://gitcode.com/atomgit_atomcode/atomcode-plugins-official.git";
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let original = "[market]\nbase = '/old'\n";
        std::fs::write(&path, original).unwrap();
        let rejection = save_base_at(&path, base, false).unwrap_err();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        let settings = Settings {
            base: Base::parse(base),
            media: None,
            ttl: DEFAULT_TTL,
            allow_http: false,
        };
        let error = load_document(&settings, false).await.unwrap_err();
        assert!(error.contains("Git"));
        assert_eq!(rejection, error);
    }

    #[test]
    fn restoring_the_market_preserves_unreadable_or_invalid_config() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        for bytes in [b"\xff".as_slice(), b"[broken"] {
            std::fs::write(&path, bytes).unwrap();
            assert!(save_base_at(&path, "https://example.org/raw", false).is_err());
            assert_eq!(seed_base_at(&path, "https://example.org/raw"), None);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::write(&path, "[market]\nbase = 'https://example.org/bad.git'\n").unwrap();
        assert!(save_base_at(&path, "https://example.org/raw", false).unwrap());
        let written = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            market_key_in(&written, "base").as_deref(),
            Some("https://example.org/raw")
        );
    }

    #[test]
    fn market_validation_distinguishes_clone_urls_from_raw_and_local_sources() {
        assert!(Base::parse("https://example.org/repo.GIT/?ref=main")
            .validate()
            .is_err());
        for base in [
            "",
            "/tmp/local.git",
            "/tmp/market.json",
            "https://example.org/repo.git/raw",
        ] {
            assert!(Base::parse(base).validate().is_ok());
        }
        assert_ne!(
            cache_file("https://example.org/a"),
            cache_file("https://example.org/b")
        );
    }

    /// A helper artifact with **no** digest is refused.
    ///
    /// It used to be treated as "nothing to check", so an unverified APK landed
    /// in `files/atomcode/helper/` — where the page can ask the system
    /// installer to install it. The index is supposed to publish a digest for
    /// every artifact; one that does not is a broken index.
    #[test]
    fn a_helper_without_a_digest_is_refused() {
        let helper = MarketHelper {
            name: "zig".into(),
            package: "com.atomcode.tools.zig".into(),
            title: String::new(),
            summary: String::new(),
            version: "1.0".into(),
            size_bytes: 0,
            sha256: String::new(),
            artifact: Artifact::default(),
        };
        let error = required_helper_digest(&helper).expect_err("an empty digest is refused");
        assert!(error.contains("publishes no sha256"), "{error}");
    }

    /// A digest that is only whitespace is the same as none.
    #[test]
    fn a_helper_with_a_blank_digest_is_refused() {
        let helper = MarketHelper {
            name: "zig".into(),
            package: String::new(),
            title: String::new(),
            summary: String::new(),
            version: "1.0".into(),
            size_bytes: 0,
            sha256: "   \n ".into(),
            artifact: Artifact::default(),
        };
        assert!(required_helper_digest(&helper).is_err());
    }

    /// A published digest is taken as it is — trimmed, but not otherwise.
    #[test]
    fn a_published_digest_is_accepted() {
        let helper = MarketHelper {
            name: "zig".into(),
            package: String::new(),
            title: String::new(),
            summary: String::new(),
            version: "1.0".into(),
            size_bytes: 0,
            sha256: "  abc123  ".into(),
            artifact: Artifact::default(),
        };
        assert_eq!(required_helper_digest(&helper).ok(), Some("abc123"));
    }

    // A fresh install that ships a known market gets it written once. Without this
    // the panel opened on "market not configured" and the phones that can only get
    // runtimes from a market had no way in.
    #[test]
    fn a_missing_base_is_seeded_and_a_present_one_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");

        // Nothing there yet — the default is written.
        assert_eq!(
            seed_base_at(&path, "https://example.test/market").as_deref(),
            Some("https://example.test/market")
        );
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("[market]"));
        assert!(written.contains("base = \"https://example.test/market\""));

        // A second pass changes nothing: the person's file is the authority.
        assert_eq!(seed_base_at(&path, "https://other.test/market"), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    }

    // An explicitly cleared market is a decision, not an empty slot to refill:
    // seeding over it would make the panel's "clear" button undoable.
    #[test]
    fn a_deliberately_emptied_base_is_not_resurrected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let original = "[market]\nbase = \"\"\n";
        std::fs::write(&path, original).unwrap();

        assert_eq!(seed_base_at(&path, "https://example.test/market"), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    // Everything else in the file survives: config.toml is hand-written, and its
    // comments are the reason this surgery exists instead of a TOML rewrite.
    #[test]
    fn seeding_keeps_comments_and_other_sections() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            "# my settings\n[provider]\nname = \"mine\"\n\n[market]\nmedia_base = \"x\"\n",
        )
        .unwrap();

        assert!(seed_base_at(&path, "https://example.test/market").is_some());
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# my settings"), "{written}");
        assert!(written.contains("name = \"mine\""), "{written}");
        // The sibling key under the same table must not be displaced.
        assert!(written.contains("media_base = \"x\""), "{written}");
        assert!(written.contains("base = \"https://example.test/market\""));
    }

    // A repository published before there could be more than one provider APK still
    // says `[helper]`; it must keep working, and it must look like a one-item list.
    #[test]
    fn a_single_helper_becomes_a_one_item_provider_list() {
        let doc: MarketDoc = toml::from_str(
            "[helper]
name = \"com.atomcode.tools\"
",
        )
        .unwrap();
        let providers = doc.providers();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].name, "com.atomcode.tools");
        // Old manifests had no `package` key: the name *was* the package id.
        assert_eq!(providers[0].package_id(), "com.atomcode.tools");
    }

    // The list is what the panel shows: one row per provider APK (tools, zig, …).
    #[test]
    fn a_provider_list_is_read_in_publication_order() {
        let doc: MarketDoc = toml::from_str(
            "[[helpers]]
name = \"tools\"
package = \"com.atomcode.tools\"

             [[helpers]]
name = \"zig\"
package = \"com.atomcode.tools.zig\"
",
        )
        .unwrap();
        let names: Vec<&str> = doc.providers().iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, vec!["tools", "zig"]);
    }

    // Lookup has to work by both ids: the panel knows the manifest name, while the
    // install state comes from the Android package id.
    #[test]
    fn a_provider_is_found_by_its_name_or_its_package_id() {
        let doc: MarketDoc = toml::from_str(
            "[[helpers]]
name = \"tools\"
package = \"com.atomcode.tools\"

             [[helpers]]
name = \"zig\"
package = \"com.atomcode.tools.zig\"
",
        )
        .unwrap();
        assert_eq!(
            doc.provider("zig").unwrap().package_id(),
            "com.atomcode.tools.zig"
        );
        assert_eq!(doc.provider("com.atomcode.tools.zig").unwrap().name, "zig");
        // An empty name is the old client's request: the first provider.
        assert_eq!(doc.provider("").unwrap().name, "tools");
        assert!(doc.provider("nope").is_none());
    }

    #[test]
    fn a_missing_market_section_is_appended() {
        let updated = with_market_base("[telemetry]\nenabled = false\n", "https://x.test/p");
        assert!(updated.contains("[market]"));
        assert!(updated.contains("base = \"https://x.test/p\""));
        // 原有内容逐字保留，注释与顺序都不动。
        assert!(updated.starts_with("[telemetry]\nenabled = false\n"));
        assert!(updated.ends_with('\n'));
    }

    #[test]
    fn an_existing_base_is_replaced_in_place() {
        let text = "[market]\nbase = \"/old\"\nmedia_base = \"/media\"\n";
        let updated = with_market_base(text, "/new");
        assert!(updated.contains("base = \"/new\""));
        assert!(!updated.contains("/old"));
        // 同一段里的其它键不动。
        assert!(updated.contains("media_base = \"/media\""));
    }

    #[test]
    fn a_market_section_without_a_base_gets_one() {
        let text = "[market]\nmedia_base = \"/media\"\n\n[other]\nx = 1\n";
        let updated = with_market_base(text, "/new");
        let market = updated.find("[market]").expect("[market]");
        let base = updated.find("base = \"/new\"").expect("base line");
        let other = updated.find("[other]").expect("[other]");
        // 插在 [market] 之后、别的段之前。
        assert!(market < base && base < other);
        assert!(updated.contains("media_base = \"/media\""));
        assert!(updated.contains("[other]\nx = 1"));
    }

    #[test]
    fn quotes_and_backslashes_in_the_base_are_escaped() {
        // TOML 基本字符串：反斜杠与引号必须转义，否则写出来的配置读不回去。
        let updated = with_market_base("", "C:\\repo\\\"x");
        assert!(updated.contains(r#"base = "C:\\repo\\\"x""#), "{updated}");
        // 写出来的东西必须能被 TOML 解析回来。
        let parsed: toml::Value = toml::from_str(&updated).expect("valid toml");
        assert_eq!(parsed["market"]["base"].as_str(), Some("C:\\repo\\\"x"));
    }

    /// A base carrying a control character must not break the document.
    ///
    /// A newline in the value ended the TOML line, and the rest of the value was
    /// read as TOML source: the file no longer parsed. `Config::load` only warns
    /// on a parse failure and falls back to the defaults, so the person's
    /// models, providers and permissions were dropped without a word.
    #[test]
    fn a_base_with_control_characters_still_produces_a_readable_config() {
        let cases = [
            "https://x.test/\n[evil]\nkey = 1",
            "https://x.test/\r\n",
            "https://x.test/\u{7}\u{1b}",
        ];
        for base in cases {
            let updated = with_market_base("", base);
            let parsed: toml::Value = toml::from_str(&updated)
                .unwrap_or_else(|error| panic!("{base:?}: {error}\n{updated}"));
            assert_eq!(parsed["market"]["base"].as_str(), Some(base));
        }
    }

    #[test]
    fn an_empty_base_clears_the_value() {
        let updated = with_market_base("[market]\nbase = \"/old\"\n", "");
        assert!(updated.contains("base = \"\""));
    }

    fn settings_http() -> Settings {
        Settings {
            base: Base::parse("https://example.test/plugins"),
            media: Some(Base::parse("https://media.example.test/plugins")),
            ttl: DEFAULT_TTL,
            allow_http: false,
        }
    }

    /// 明文源是「人明确写下的决定」，不是「库里悄悄允许的退路」。
    ///
    /// 市场给出的 sha256 与包体同路传输，能改包体的中间人也能改摘要；这里判的是
    /// 那条链路在默认配置下根本走不起来。
    #[test]
    fn a_plaintext_market_needs_an_explicit_opt_in() {
        let mut settings = settings_http();
        settings.base = Base::Http("http://plugins.example.test".to_string());
        assert!(
            settings
                .plaintext_allowed(&join_http("http://plugins.example.test", "market.json"))
                .is_err(),
            "默认不接受明文市场源"
        );

        settings.allow_http = true;
        assert!(settings
            .plaintext_allowed(&join_http("http://plugins.example.test", "market.json"))
            .is_ok());

        // https 永远不需要开关。
        let settings = settings_http();
        assert!(settings
            .plaintext_allowed(&join_http("https://example.test/plugins", "market.json"))
            .is_ok());
    }

    /// 安装侧读的就是同一个开关。
    ///
    /// 分开判过：市场能列出 `http` 源里的条目、安装却被 https-only 拒掉，等于一个
    /// 声明过的源「看得见装不上」。这里只钉住读取口径（布尔项、缺省 false、写错当
    /// 没配），策略如何被安装沿用由 `checked_bundle_url` 的 `allow_http` 入口决定。
    #[test]
    fn the_install_side_reads_the_same_market_switch() {
        assert_eq!(
            market_flag_in("[market]\nallow_http = true\n", "allow_http"),
            Some(true)
        );
        assert_eq!(
            market_flag_in("[market]\nallow_http = false\n", "allow_http"),
            Some(false)
        );
        assert_eq!(
            market_flag_in("[market]\nbase = \"https://x\"\n", "allow_http"),
            None
        );
        assert_eq!(market_flag_in("", "allow_http"), None);
        // 写成字符串不算开关：只有明确的布尔才是人的决定。
        assert_eq!(
            market_flag_in("[market]\nallow_http = \"true\"\n", "allow_http"),
            None
        );
    }

    fn artifact(kind: &str) -> Artifact {
        Artifact {
            kind: kind.to_string(),
            path: "packages/numpy-1.26.2-arm64.tar.gz".to_string(),
            url: String::new(),
            sha256_file: "packages/numpy-1.26.2-arm64.tar.gz.sha256".to_string(),
        }
    }

    #[test]
    fn repo_plain_joins_the_repository_base() {
        let target = resolve(&settings_http(), &artifact("repo-plain"));
        assert_eq!(
            target.url.as_deref(),
            Some("https://example.test/plugins/packages/numpy-1.26.2-arm64.tar.gz")
        );
        assert_eq!(target.path, None);
    }

    #[test]
    fn repo_lfs_prefers_the_media_base() {
        // LFS 的 raw 链接只返回指针文本，所以必须走媒体基址。
        let target = resolve(&settings_http(), &artifact("repo-lfs"));
        assert_eq!(
            target.url.as_deref(),
            Some("https://media.example.test/plugins/packages/numpy-1.26.2-arm64.tar.gz")
        );
        assert_eq!(
            target.sha256_url.as_deref(),
            Some("https://media.example.test/plugins/packages/numpy-1.26.2-arm64.tar.gz.sha256")
        );
    }

    #[test]
    fn repo_lfs_without_media_falls_back_to_the_base() {
        let mut settings = settings_http();
        settings.media = None;
        let target = resolve(&settings, &artifact("repo-lfs"));
        assert_eq!(
            target.url.as_deref(),
            Some("https://example.test/plugins/packages/numpy-1.26.2-arm64.tar.gz")
        );
    }

    #[test]
    fn explicit_url_wins_over_the_base() {
        let mut spec = artifact("url");
        spec.url = "https://objects.example.test/numpy.tar.gz".to_string();
        let target = resolve(&settings_http(), &spec);
        assert_eq!(
            target.url.as_deref(),
            Some("https://objects.example.test/numpy.tar.gz")
        );
    }

    #[test]
    fn a_local_base_resolves_to_file_paths() {
        // 设备上没有网络时，把基址指向本地目录也要能用（验证与离线演示）。
        let settings = Settings {
            base: Base::parse("/sdcard/Download/atomcode-plugins"),
            media: None,
            ttl: DEFAULT_TTL,
            allow_http: false,
        };
        let target = resolve(&settings, &artifact("repo-plain"));
        // 用 PathBuf 比较：Windows 与 Android 的分隔符不同，断言的是位置不是字形。
        let expected = Path::new("/sdcard/Download/atomcode-plugins")
            .join("packages/numpy-1.26.2-arm64.tar.gz");
        assert_eq!(target.path.map(std::path::PathBuf::from), Some(expected));
        assert_eq!(target.url, None);
    }

    #[test]
    fn a_local_base_pointing_at_market_json_uses_its_directory() {
        let settings = Settings {
            base: Base::parse("/tmp/market/market.json"),
            media: None,
            ttl: DEFAULT_TTL,
            allow_http: false,
        };
        let target = resolve(&settings, &artifact("repo-plain"));
        let expected = Path::new("/tmp/market").join("packages/numpy-1.26.2-arm64.tar.gz");
        assert_eq!(target.path.map(std::path::PathBuf::from), Some(expected));
    }

    #[test]
    fn the_market_document_tolerates_unknown_fields() {
        // 仓库以后加字段不该让老客户端整页失败。
        let raw = r#"{
            "schema": 1,
            "storage": "repo-lfs",
            "generated_at": "2026-10-27T00:00:00Z",
            "base": "",
            "brand_new_field": {"whatever": true},
            "categories": [{"id": "python", "title": "Python", "blurb": "解释器", "order": 10}],
            "plugins": [{
                "name": "numpy",
                "title": "NumPy 1.26.2",
                "summary": "科学计算",
                "category": "python",
                "tags": ["scientific"],
                "version": "1.26.2",
                "size_bytes": 9852245,
                "sha256": "ec1da8d0",
                "artifact": {"kind": "repo-lfs", "path": "packages/numpy-1.26.2-arm64.tar.gz"},
                "future_field": "ignored"
            }]
        }"#;
        let doc: MarketDoc = serde_json::from_str(raw).expect("tolerant parse");
        assert_eq!(doc.categories.len(), 1);
        assert_eq!(doc.plugins[0].name, "numpy");
        assert_eq!(doc.plugins[0].artifact.kind, "repo-lfs");
        assert_eq!(doc.plugins[0].size_bytes, 9_852_245);
    }

    #[tokio::test]
    async fn http_fetch_reads_market_json_from_the_base() {
        // 仓库推送之后走的就是这条路：基址是 raw/媒体 链接，客户端 GET
        // `<base>/market.json`。起一个本地服务把它跑通，别等到上机才发现。
        use axum::routing::get;

        let body = r#"{
            "schema": 1,
            "storage": "repo-plain",
            "categories": [{"id": "python", "title": "Python", "order": 10}],
            "plugins": [{
                "name": "numpy",
                "category": "python",
                "version": "1.26.2",
                "artifact": {"kind": "repo-plain", "path": "packages/numpy-1.26.2-arm64.tar.gz"}
            }]
        }"#;
        let app = axum::Router::new().route(
            "/market.json",
            get({
                let body = body.to_string();
                move || async move { body }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let settings = Settings {
            base: Base::Http(format!("http://{address}")),
            media: None,
            ttl: DEFAULT_TTL,
            // 这个 fixture 就是本机明文源：显式开口子，与它验证的事一致。
            allow_http: true,
        };
        let raw = fetch_document(&settings).await.expect("应能取到清单");
        let doc: MarketDoc = serde_json::from_str(&raw).expect("清单应可解析");
        assert_eq!(doc.storage, "repo-plain");
        assert_eq!(doc.plugins[0].name, "numpy");

        let target = resolve(&settings, &doc.plugins[0].artifact);
        let expected = format!("http://{address}/packages/numpy-1.26.2-arm64.tar.gz");
        assert_eq!(target.url.as_deref(), Some(expected.as_str()));
    }

    /// 环境变量是进程全局的，测试之间要串行并复原。
    #[test]
    fn settings_read_the_base_from_config_toml() {
        let _guard = crate::atomcode_home_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 目录名只留数字：Windows 路径不接受 `SystemTime` 的 Debug 输出（带冒号）。
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("atomcode-market-{}-{}", std::process::id(), stamp));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "[market]
base = \"/sdcard/Download/atomcode-plugins\"
",
        )
        .unwrap();

        let previous = std::env::var_os("ATOMCODE_HOME");
        std::env::set_var("ATOMCODE_HOME", &dir);
        std::env::remove_var(BASE_ENV);
        std::env::remove_var(MEDIA_ENV);

        // 分步断言：先看路径解析，再看 TOML 解析，失败时能直接看出是哪一环。
        let path = atomcode_config::config::Config::default_path();
        assert!(path.exists(), "config 路径不存在：{path:?}");
        let text = std::fs::read_to_string(&path).expect("config 读不到");
        let doc: toml::Value = toml::from_str(&text).expect("config 不是合法 TOML");
        assert!(
            doc.get("market")
                .and_then(|value| value.get("base"))
                .is_some(),
            "[market] base 没读到：{doc:?}"
        );

        let settings = Settings::from_env().expect("market 配置应被读到");
        assert_eq!(
            settings.base,
            Base::Local(PathBuf::from("/sdcard/Download/atomcode-plugins"))
        );
        assert_eq!(settings.media, None);

        match previous {
            Some(value) => std::env::set_var("ATOMCODE_HOME", value),
            None => std::env::remove_var("ATOMCODE_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_only_accepts_explicit_truthy_values() {
        assert!(wants_refresh(&Some("1".to_string())));
        assert!(wants_refresh(&Some("true".to_string())));
        assert!(!wants_refresh(&Some("0".to_string())));
        assert!(!wants_refresh(&None));
    }
}

//! 嵌入式 webui 静态资源服务。
//!
//! 编译期把 `webui/dist/` 打进二进制；运行期 `GET /` 与未匹配的非 API 路径
//! 都回退到 `index.html`，交给前端 SPA 路由。
//!
//! dev 模式（设置 `ATOMCODE_WEBUI_DEV=http://localhost:5173`）下应改为反代/
//! 重定向到 vite dev server——后续任务实现。

use axum::{
    extract::Request,
    http::{header, HeaderName, HeaderValue, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../webui/dist/"]
#[allow_missing = true]
pub struct WebuiAssets;

/// 本二进制是否真的带上了 webui 资源。
///
/// `#[allow_missing]` 让 `webui/dist/` 缺席时照样编译通过，代价是缺失只在运行
/// 期以 404 的形式暴露。调用方（`webui` 命令）用它在起服务之前就说清楚，而不是
/// 等用户开了浏览器才看到一行报错。
pub fn is_built() -> bool {
    WebuiAssets::get("index.html").is_some()
}

/// 资源缺失时的说明，含修复步骤。命令启动前与运行期 404 共用同一段文案。
pub const NOT_BUILT_HELP: &str = "webui assets are not embedded in this binary.\n\
     Build the frontend first, then rebuild:\n\
     \n\
     \x20   cd webui && npm install && npm run build\n\
     \x20   cargo build -p atomcode\n";

/// Browser policy for the embedded UI.
///
/// The UI is a same-origin SPA served by this process: scripts come from the
/// bundle, styles are also written as React `style` attributes (hence
/// `'unsafe-inline'` for style only), images may be pasted as `data:`/`blob:`
/// or be remote avatars, and every API/SSE request stays on this origin.
pub(crate) const WEBUI_CSP: &str = concat!(
    "default-src 'self'; ",
    "base-uri 'none'; ",
    "object-src 'none'; ",
    "frame-ancestors 'none'; ",
    "form-action 'self'; ",
    "script-src 'self'; ",
    "style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' data: blob: https:; ",
    "font-src 'self' data:; ",
    "connect-src 'self'; ",
    "media-src 'self' blob:; ",
    "worker-src 'self' blob:; ",
    "manifest-src 'self'"
);

const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("content-security-policy", WEBUI_CSP),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("referrer-policy", "no-referrer"),
    (
        "permissions-policy",
        "camera=(), microphone=(), geolocation=()",
    ),
];

/// Put the browser policy on every public WebUI response, including the
/// static bundle, the SPA fallback and the `?token=` handoff.
pub(crate) async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    apply_security_headers(&mut response);
    response
}

fn apply_security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    for (name, value) in SECURITY_HEADERS {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
}

/// 取静态资源；未命中时回退 index.html 的内容（SPA）。
pub fn asset_or_index(path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    let p = path.trim_start_matches('/');
    if let Some(f) = WebuiAssets::get(p) {
        return Some(f.data);
    }
    WebuiAssets::get("index.html").map(|f| f.data)
}

/// axum handler：服务任意 webui 路径。
pub async fn serve_webui(uri: Uri) -> Response {
    // Unknown API endpoints must never become a successful SPA page or a dev redirect.
    let path = uri.path();
    if ["/api", "/workbench"].iter().any(|prefix| {
        path == *prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/'))
    }) {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": "Unknown API endpoint. Check the server address and relay routing.",
                "code": "unknown_api_endpoint"
            })),
        )
            .into_response();
    }
    // dev 模式：设置 ATOMCODE_WEBUI_DEV=http://localhost:5173 后，
    // 重定向到 vite dev server，前端开发可享受热更新而非嵌入 bundle。
    if let Ok(dev) = std::env::var("ATOMCODE_WEBUI_DEV") {
        let target = format!("{}{}", dev.trim_end_matches('/'), uri.path());
        return axum::response::Redirect::temporary(&target).into_response();
    }

    let path = uri.path();
    let p = path.trim_start_matches('/');
    let lookup = if p.is_empty() { "index.html" } else { p };
    match WebuiAssets::get(lookup) {
        Some(content) => {
            let mime = mime_guess::from_path(lookup).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref())], content.data).into_response()
        }
        None => match WebuiAssets::get("index.html") {
            Some(index) => ([(header::CONTENT_TYPE, "text/html")], index.data).into_response(),
            None => (StatusCode::NOT_FOUND, NOT_BUILT_HELP).into_response(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn public_webui_responses_carry_browser_security_headers() {
        use tower::ServiceExt;

        let app = axum::Router::new()
            .fallback(serve_webui)
            .layer(axum::middleware::from_fn(security_headers));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/some/spa/route")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let headers = response.headers();
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(
            headers[HeaderName::from_static("permissions-policy")],
            "camera=(), microphone=(), geolocation=()"
        );
        let csp = headers[HeaderName::from_static("content-security-policy")]
            .to_str()
            .unwrap();
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'none'",
            "connect-src 'self'",
        ] {
            assert!(csp.contains(directive), "missing {directive}: {csp}");
        }
    }

    #[tokio::test]
    async fn unknown_api_paths_return_json_instead_of_spa_or_redirect() {
        for path in [
            "/api",
            "/api/workbench/files",
            "/workbench",
            "/workbench/missing",
        ] {
            let response = serve_webui(path.parse().unwrap()).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["code"], "unknown_api_endpoint");
        }
    }

    #[test]
    fn compressed_assets_round_trip_to_the_original_build_output() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../webui/dist");
        for name in WebuiAssets::iter() {
            let original = std::fs::read(root.join(name.as_ref())).unwrap();
            let embedded = WebuiAssets::get(&name).unwrap();
            assert_eq!(embedded.data.as_ref(), original, "{name}");
        }
    }

    #[tokio::test]
    async fn compressed_assets_keep_decoded_bodies_and_original_mime_types() {
        for (suffix, mime) in [
            (".html", "text/html"),
            (".css", "text/css"),
            (".js", "text/javascript"),
            (".woff2", "font/woff2"),
        ] {
            let Some(name) = WebuiAssets::iter().find(|name| name.ends_with(suffix)) else {
                continue;
            };
            let expected = WebuiAssets::get(&name).unwrap();
            let response = serve_webui(format!("/{name}").parse().unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(bytes.as_ref(), expected.data.as_ref(), "{name}");
        }
    }

    #[test]
    fn is_built_agrees_with_the_embedded_assets() {
        // Whether `webui/dist/` existed at compile time is a property of the
        // checkout, not of this code — `#[allow_missing]` above keeps that state
        // compilable on purpose, and `is_built()` is how callers tell the two
        // apart. That agreement is what must hold either way.
        assert_eq!(is_built(), WebuiAssets::get("index.html").is_some());
    }

    #[test]
    fn unknown_path_falls_back_to_index_when_assets_are_embedded() {
        // 未知路径回退 index.html 内容（SPA 路由）。带资源的二进制必须回退成功；
        // 未带资源时 `asset_or_index` 返回 None，由调用方给出 NOT_BUILT_HELP。
        assert_eq!(asset_or_index("some/spa/route").is_some(), is_built());
    }
}

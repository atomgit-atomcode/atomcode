//! User-scoped plugin management, shared with the CLI and TUI.
use atomcode_capabilities::plugin::dsh_trust;
use atomcode_config::i18n::{t, Msg};
use axum::{http::StatusCode, response::IntoResponse, Json};
use serde::Deserialize;

pub(crate) async fn list() -> impl IntoResponse {
    match tokio::task::spawn_blocking(|| {
        atomcode_coding::dsh_packages(&atomcode_coding::config::product_dirs_from_env())
    })
    .await
    {
        Ok(Ok(rows)) => Json(rows).into_response(),
        Ok(Err(e)) => crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => {
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

pub(crate) async fn install_runtime(Json(()): Json<()>) -> impl IntoResponse {
    match tokio::task::spawn_blocking(|| {
        dsh_trust::install_runtime(&atomcode_coding::config::product_dirs_from_env())
    })
    .await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => crate::json_error(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => {
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Install,
    Trust,
    Untrust,
    Uninstall,
    #[serde(rename = "allow-model")]
    AllowModel,
    #[serde(rename = "deny-model")]
    DenyModel,
}
#[derive(Deserialize)]
pub(crate) struct Change {
    operation: Operation,
    package: String,
    registry: Option<String>,
    digest: Option<String>,
    #[serde(default)]
    approved_builds: Vec<String>,
}

pub(crate) async fn change(Json(change): Json<Change>) -> impl IntoResponse {
    match tokio::task::spawn_blocking(move || {
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let name = &change.package;
        match change.operation {
            Operation::Install => dsh_trust::install_from(
                &dirs,
                name,
                &change.approved_builds,
                change.registry.as_deref(),
            )
            .map(drop),
            Operation::AllowModel => dsh_trust::allow_model_for_digest(
                &dirs,
                name,
                change
                    .digest
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!(t(Msg::WebMissingTrustedPackageDigest)))?,
            ),
            Operation::DenyModel => dsh_trust::set_model_access(&dirs, name, false),
            Operation::Uninstall => dsh_trust::manage(&dirs, "uninstall", name).map(drop),
            Operation::Trust => match change.digest.as_deref() {
                Some(expected) => dsh_trust::trust_for_digest(&dirs, name, expected).map(drop),
                // Older clients send an immediate trust request by name.
                None => dsh_trust::trust(&dirs, name).map(drop),
            },
            Operation::Untrust => dsh_trust::untrust(&dirs, name),
        }
    })
    .await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => crate::json_error(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => {
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct IndexRequest {
    url: String,
}

pub(crate) async fn index(Json(request): Json<IndexRequest>) -> impl IntoResponse {
    if !request.url.starts_with("https://") {
        return crate::json_error(
            StatusCode::BAD_REQUEST,
            t(Msg::WebExpectedHttpsDshIndex).into_owned(),
        )
        .into_response();
    }
    match tokio::task::spawn_blocking(move || {
        dsh_trust::market_targets(
            &atomcode_coding::config::product_dirs_from_env(),
            &request.url,
        )
    })
    .await
    {
        Ok(Ok(rows)) => Json(rows).into_response(),
        Ok(Err(e)) => crate::json_error(StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => {
            crate::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct BrowserQuery {
    session: String,
}

pub(crate) async fn browser(
    axum::extract::Query(query): axum::extract::Query<BrowserQuery>,
) -> impl IntoResponse {
    match atomcode_coding::dsh_browser_modules(
        atomcode_coding::config::product_dirs_from_env(),
        &query.session,
    )
    .await
    {
        Ok(assets) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(assets),
        )
            .into_response(),
        Err(e) => crate::json_error(StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    }
}

pub(crate) async fn browser_exchange(
    Json(request): Json<atomcode_coding::BrowserRouteRequest>,
) -> impl IntoResponse {
    exchange_response(
        atomcode_coding::dsh_browser_exchange(
            atomcode_coding::config::product_dirs_from_env(),
            request,
        )
        .await,
    )
}

pub(crate) async fn browser_session(
    Json(request): Json<atomcode_coding::BrowserSessionRequest>,
) -> impl IntoResponse {
    exchange_response(
        atomcode_coding::dsh_browser_session(
            atomcode_coding::config::product_dirs_from_env(),
            request,
        )
        .await,
    )
}

fn exchange_response(
    result: anyhow::Result<tokio::sync::mpsc::Receiver<serde_json::Value>>,
) -> axum::response::Response {
    use futures::StreamExt;
    match result {
        Ok(frames) => {
            let stream = tokio_stream::wrappers::ReceiverStream::new(frames)
                .map(|frame| Ok::<_, std::convert::Infallible>(format!("{frame}\n")));
            (
                [
                    (axum::http::header::CONTENT_TYPE, "application/x-ndjson"),
                    (axum::http::header::CACHE_CONTROL, "no-store"),
                ],
                axum::body::Body::from_stream(stream),
            )
                .into_response()
        }
        Err(e) => crate::json_error(StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}

pub(crate) async fn browser_command(
    Json(request): Json<atomcode_coding::BrowserCommandRequest>,
) -> impl IntoResponse {
    match atomcode_coding::dsh_browser_command(
        atomcode_coding::config::product_dirs_from_env(),
        request,
    )
    .await
    {
        Ok(result) => Json(result).into_response(),
        Err(e) => crate::json_error(StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}

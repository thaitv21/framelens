//! Minimal blocking client for the Figma REST API.

use std::{
    collections::HashMap,
    io::Read,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client as Http, Response};
use serde::Deserialize;
use serde_json::Value;

use crate::progress::{Progress, log};

const BASE: &str = "https://api.figma.com/v1";

/// API root; `FRAMELENS_API_BASE` points it at a mock server during development.
fn base() -> String {
    crate::config::env_var("API_BASE")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_else(|| BASE.to_owned())
}

/// A non-success response from the Figma API.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

/// Figma refuses to serve very large documents in one response (HTTP 400,
/// "Request too large"); the caller must ask for smaller parts.
pub fn is_too_large(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<ApiError>()
            .is_some_and(|a| a.status == 400 && a.message.to_lowercase().contains("too large"))
    })
}

#[derive(Clone)]
pub struct Client {
    http: Http,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Result<Self> {
        let http = Http::builder()
            .timeout(Duration::from_secs(600))
            .user_agent(concat!("framelens/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http, token })
    }

    /// `GET /v1/files/:key` — the document tree, or part of it when `query` has
    /// `depth` / `ids`. One API call.
    ///
    /// Figma builds the JSON before answering, which can take a while for big files;
    /// the body is then streamed so `progress` can show the bytes received.
    pub fn file(
        &self,
        key: &str,
        query: &[(&str, String)],
        progress: &Progress,
    ) -> Result<Vec<u8>> {
        progress.stage("Waiting for Figma to prepare the file…");
        let mut resp = self.get(&format!("{}/files/{key}", base()), query)?;
        progress.stage("Downloading file…");
        let started = Instant::now();
        let mut body = Vec::with_capacity(resp.content_length().unwrap_or(0) as usize);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = resp
                .read(&mut buf)
                .context("failed to read Figma file response")?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
            progress.add_bytes(n as u64);
        }
        log(&format!(
            "files/{key}: downloaded {:.1} MB in {:.1}s",
            body.len() as f64 / 1_048_576.0,
            started.elapsed().as_secs_f64()
        ));
        Ok(body)
    }

    /// `GET /v1/images/:key?format=svg` — render URLs for the given nodes. One API call.
    /// A `None` URL means Figma could not render that node.
    pub fn svg_urls(&self, key: &str, ids: &[String]) -> Result<HashMap<String, Option<String>>> {
        #[derive(Deserialize)]
        struct Images {
            err: Option<String>,
            #[serde(default)]
            images: HashMap<String, Option<String>>,
        }
        let query = [
            ("ids", ids.join(",")),
            ("format", "svg".to_owned()),
            ("svg_outline_text", "true".to_owned()),
            // Exact node bounds, so overlays line up with `absoluteBoundingBox`.
            ("use_absolute_bounds", "true".to_owned()),
            // `data-node-id` on every element: one layer can be cut out later.
            ("svg_include_node_id", "true".to_owned()),
        ];
        let body: Images = self
            .get(&format!("{}/images/{key}", base()), &query)?
            .json()
            .context("unexpected response from Figma images API")?;
        if let Some(err) = body.err {
            bail!("Figma could not render images: {err}");
        }
        Ok(body.images)
    }

    /// Downloads a rendered image. These are CDN links and do not count
    /// against the API rate limit, so no token is sent.
    pub fn download(&self, url: &str) -> Result<Vec<u8>> {
        let resp = self.http.get(url).send()?.error_for_status()?;
        Ok(resp.bytes()?.to_vec())
    }

    fn get(&self, url: &str, query: &[(&str, String)]) -> Result<Response> {
        let path = url.trim_start_matches(&base()).to_owned();
        let started = Instant::now();
        let resp = self
            .http
            .get(url)
            .header("X-Figma-Token", &self.token)
            .query(query)
            .send()
            .map_err(|e| {
                log(&format!(
                    "GET {path}: request failed after {:.1}s: {e}",
                    started.elapsed().as_secs_f64()
                ));
                e
            })
            .context("cannot reach api.figma.com")?;
        log(&format!(
            "GET {path}: HTTP {} after {:.1}s",
            resp.status().as_u16(),
            started.elapsed().as_secs_f64()
        ));
        check(resp)
    }
}

fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let retry_after = header("retry-after");
    let limit_type = header("x-figma-rate-limit-type");
    let body = resp.text().unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("err")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    log(&format!(
        "  error body: {}",
        body.chars().take(500).collect::<String>()
    ));

    let message = match status.as_u16() {
        429 => {
            let mut s = "Rate limited by Figma".to_owned();
            if let Some(t) = limit_type {
                s += &format!(" ({t} limit)");
            }
            if let Some(r) = retry_after {
                s += &format!(", retry after {r}s");
            }
            format!("{s}. Cached data is still available.")
        }
        403 => format!(
            "Access denied (403): {msg}. The token works only for files its own account can open; \
             check you created it while signed in to the account that has access."
        ),
        404 => format!("File not found (404): {msg}"),
        _ => format!("Figma API error {status}: {msg}"),
    };
    Err(ApiError {
        status: status.as_u16(),
        message,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_too_large() {
        let e: anyhow::Error = ApiError {
            status: 400,
            message: "Figma API error 400 Bad Request: Request too large. If applicable, filter by query params.".into(),
        }
        .into();
        assert!(is_too_large(&e.context("while opening")));
        let other: anyhow::Error = ApiError {
            status: 400,
            message: "Bad ids".into(),
        }
        .into();
        assert!(!is_too_large(&other));
        assert!(!is_too_large(&anyhow::anyhow!(
            "too large but not an API error"
        )));
    }
}

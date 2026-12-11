//! Minimal blocking client for the Figma REST API.

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client as Http, Response};
use serde::Deserialize;
use serde_json::Value;

const BASE: &str = "https://api.figma.com/v1";

#[derive(Clone)]
pub struct Client {
    http: Http,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Result<Self> {
        let http = Http::builder()
            .timeout(Duration::from_secs(600))
            .user_agent(concat!("figma-lite/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http, token })
    }

    /// `GET /v1/files/:key` — the whole document tree. One API call.
    pub fn file(&self, key: &str) -> Result<Vec<u8>> {
        let resp = self.get(&format!("{BASE}/files/{key}"), &[])?;
        Ok(resp
            .bytes()
            .context("failed to read Figma file response")?
            .to_vec())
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
        ];
        let body: Images = self
            .get(&format!("{BASE}/images/{key}"), &query)?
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
        let resp = self
            .http
            .get(url)
            .header("X-Figma-Token", &self.token)
            .query(query)
            .send()
            .context("cannot reach api.figma.com")?;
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

    match status.as_u16() {
        429 => {
            let mut s = "Rate limited by Figma".to_owned();
            if let Some(t) = limit_type {
                s += &format!(" ({t} limit)");
            }
            if let Some(r) = retry_after {
                s += &format!(", retry after {r}s");
            }
            bail!("{s}. Cached data is still available.")
        }
        403 => bail!("Access denied (403): {msg}. Check the token and that it can read this file."),
        404 => bail!("File not found (404): {msg}"),
        _ => bail!("Figma API error {status}: {msg}"),
    }
}

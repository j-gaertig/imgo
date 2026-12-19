use std::time::Duration;

use anyhow::{Context, Result, ensure};
use percent_encoding::percent_decode_str;
use ureq::{Agent, Body, ResponseExt, http::Response};
use url::Url;

pub fn get(url: &str) -> Result<Response<Body>> {
    request(url, None)?.context("Unexpected empty HTTP response")
}

fn request(url: &str, etag: Option<&str>) -> Result<Option<Response<Body>>> {
    let url = Url::parse(url)?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Expected an HTTP or HTTPS URL"
    );
    let agent: Agent = Agent::config_builder()
        .user_agent(concat!("imgo/", env!("CARGO_PKG_VERSION")))
        .https_only(url.scheme() == "https")
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut request = agent.get(url.as_str());
    if let Some(tag) = etag {
        request = request.header("If-None-Match", tag);
    }
    let response = request.call().with_context(|| {
        format!(
            "Failed to fetch data from {}",
            url.host_str().unwrap_or_default()
        )
    })?;
    if response.status() == 304 && etag.is_some() {
        return Ok(None);
    }
    ensure!(
        response.status() == 200,
        "Unexpected HTTP status: {}",
        response.status()
    );
    Ok(Some(response))
}

pub fn small_file(url: &str) -> Result<Vec<u8>> {
    Ok(get(url)?
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_vec()?)
}

pub fn filename(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let last = url.path_segments()?.next_back()?;
    (!last.is_empty()).then(|| percent_decode_str(last).decode_utf8_lossy().into_owned())
}

pub fn direct(url: &str, etag: Option<&str>) -> Result<Option<(String, Response<Body>)>> {
    let Some(response) = request(url, etag)? else {
        return Ok(None);
    };
    let disposition = response
        .headers()
        .get("Content-Disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.split(';')
                .find_map(|field| field.trim().strip_prefix("filename="))
        })
        .map(|s| s.trim_matches('"').to_owned());
    let redirected = filename(&response.get_uri().to_string());
    let original = filename(url);
    let names = [disposition, redirected, original];
    let name = names
        .iter()
        .flatten()
        .find(|n| n.to_ascii_lowercase().ends_with(".appimage"))
        .or_else(|| names.iter().flatten().next())
        .cloned()
        .unwrap_or_else(|| "download".to_owned());
    Ok(Some((name, response)))
}

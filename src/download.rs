use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use percent_encoding::percent_decode_str;
use ureq::{Agent, Body, ResponseExt, http::Response};
use url::Url;

const SMALL_FILE_LIMIT: u64 = 16 * 1024 * 1024;

fn gh<T>(
    endpoint: &str,
    accept: &str,
    offset: u64,
    consume: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    let mut command = Command::new("gh");
    command.args(["api", "--hostname", "github.com", "-H", accept, endpoint]);
    if offset > 0 {
        command.args(["--include", "-H", &format!("Range: bytes={offset}-")]);
    }
    let mut child = command
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start GitHub CLI (gh)")?;
    let result = consume(&mut child.stdout.take().unwrap());
    // Stop a transfer early if the consumer rejects the header or size.
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let value = result.with_context(|| format!("Could not read gh api response for {endpoint}"))?;
    ensure!(
        status.success(),
        "gh api failed for {endpoint}. Check 'gh auth status' and repository access."
    );
    Ok(value)
}

fn limited(input: &mut dyn Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(SMALL_FILE_LIMIT + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= SMALL_FILE_LIMIT,
        "GitHub response too large"
    );
    Ok(data)
}

pub fn github_json(endpoint: &str) -> Result<Vec<u8>> {
    gh(endpoint, "Accept: application/vnd.github+json", 0, limited)
}

pub fn github_asset<T>(
    endpoint: &str,
    offset: u64,
    size: Option<u64>,
    consume: impl FnOnce(&mut dyn Read, u64) -> Result<T>,
) -> Result<T> {
    gh(
        endpoint,
        "Accept: application/octet-stream",
        offset,
        |input| {
            if offset == 0 {
                return consume(input, 0);
            }
            // gh --include prints the final response headers before the binary payload.
            let mut reader = BufReader::new(input);
            let mut headers = reader.by_ref().take(65536).lines();
            let status = headers.next().context("Missing GitHub response")??;
            let mut range = None;
            loop {
                let line = headers.next().context("Incomplete GitHub headers")??;
                if line.is_empty() {
                    break;
                }
                if let Some((key, value)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("Content-Range")
                {
                    range = Some(value.trim().to_owned());
                }
            }
            match status.split_whitespace().nth(1) {
                Some("200") => consume(&mut reader, 0),
                Some("206") if valid_range(range.as_deref(), offset, size) => {
                    consume(&mut reader, offset)
                }
                _ => anyhow::bail!("Unexpected GitHub range response"),
            }
        },
    )
}

pub fn github_small_asset(endpoint: &str) -> Result<Vec<u8>> {
    gh(endpoint, "Accept: application/octet-stream", 0, limited)
}

fn valid_range(range: Option<&str>, offset: u64, size: Option<u64>) -> bool {
    size.is_some_and(|n| n > offset && range == Some(&format!("bytes {offset}-{}/{n}", n - 1)))
}

pub fn request(
    url: &str,
    etag: Option<&str>,
    offset: u64,
    size: Option<u64>,
) -> Result<Option<Response<Body>>> {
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
    if offset > 0 {
        request = request.header("Range", format!("bytes={offset}-"));
        if let Some(tag) = etag {
            request = request.header("If-Range", tag);
        }
    } else if let Some(tag) = etag {
        request = request.header("If-None-Match", tag);
    }
    let response = match request.header("Accept-Encoding", "identity").call() {
        Err(ureq::Error::StatusCode(416)) if offset > 0 => {
            return self::request(url.as_str(), None, 0, None);
        }
        other => other,
    }
    .with_context(|| {
        format!(
            "Failed to fetch data from {}",
            url.host_str().unwrap_or_default()
        )
    })?;
    if response.status() == 206 && offset > 0 {
        let range = response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok());
        let tag = response.headers().get("etag").and_then(|v| v.to_str().ok());
        if !valid_range(range, offset, size) || (tag.is_some() && etag.is_some() && tag != etag) {
            return self::request(url.as_str(), None, 0, None);
        }
        return Ok(Some(response));
    }
    if response.status() == 304 && etag.is_some() && offset == 0 {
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
    Ok(request(url, None, 0, None)?
        .context("Unexpected empty HTTP response")?
        .body_mut()
        .with_config()
        .limit(SMALL_FILE_LIMIT)
        .read_to_vec()?)
}

pub fn filename(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let last = url.path_segments()?.next_back()?;
    (!last.is_empty()).then(|| percent_decode_str(last).decode_utf8_lossy().into_owned())
}

pub fn response_filename(url: &str, response: &Response<Body>) -> String {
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
    names
        .iter()
        .flatten()
        .find(|n| n.to_ascii_lowercase().ends_with(".appimage"))
        .or_else(|| names.iter().flatten().next())
        .cloned()
        .unwrap_or_else(|| "download".to_owned())
}

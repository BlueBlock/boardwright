//! S3 / Cloudflare R2 `BlobStore` implementation with AWS SigV4 signing and short-lived
//! (`<= 300s`) presigned CDN download redirects preserving RBAC checks in `bw-web`.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use bw_core::blob::{BlobError, BlobStore, validate_storage_key};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode};
use sha2::{Digest as _, Sha256};
use url::Url;

pub const MAX_PRESIGN_TTL_SECS: u64 = 300;

#[derive(Debug, Clone)]
pub struct S3Config {
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub presign_ttl_seconds: u64,
}

#[derive(Debug, Clone)]
pub struct S3BlobStore {
    cfg: S3Config,
    client: Client,
    base_url: Url,
}

impl S3BlobStore {
    pub fn new(mut cfg: S3Config) -> Result<Self, BlobError> {
        if cfg.bucket.trim().is_empty()
            || cfg.access_key_id.trim().is_empty()
            || cfg.secret_access_key.trim().is_empty()
        {
            return Err(BlobError::Io(
                "S3 bucket, access_key_id, and secret_access_key must be non-empty".to_string(),
            ));
        }
        if cfg.region.trim().is_empty() {
            cfg.region = "auto".to_string();
        }
        cfg.presign_ttl_seconds = cfg.presign_ttl_seconds.clamp(1, MAX_PRESIGN_TTL_SECS);
        let endpoint_str = if cfg.endpoint.trim().is_empty() {
            format!("https://s3.{}.amazonaws.com", cfg.region.trim())
        } else {
            cfg.endpoint.trim().trim_end_matches('/').to_string()
        };
        let base_url = Url::parse(&endpoint_str)
            .map_err(|e| BlobError::Io(format!("invalid S3 endpoint '{endpoint_str}': {e}")))?;

        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| BlobError::Io(e.to_string()))?;

        Ok(Self {
            cfg,
            client,
            base_url,
        })
    }

    pub fn presign_url_at(
        &self,
        key: &str,
        ttl: Duration,
        content_disposition: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<String, BlobError> {
        validate_storage_key(key)?;
        let effective_ttl = ttl
            .as_secs()
            .min(self.cfg.presign_ttl_seconds)
            .clamp(1, MAX_PRESIGN_TTL_SECS);
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let credential = format!("{}/{credential_scope}", self.cfg.access_key_id);

        let object_url = self.object_url(key);
        let host = host_header_value(&object_url);
        let canonical_uri = object_url.path().to_string();

        let mut query_params: BTreeMap<String, String> = BTreeMap::new();
        query_params.insert(
            "X-Amz-Algorithm".to_string(),
            "AWS4-HMAC-SHA256".to_string(),
        );
        query_params.insert("X-Amz-Credential".to_string(), credential);
        query_params.insert("X-Amz-Date".to_string(), amz_date.clone());
        query_params.insert("X-Amz-Expires".to_string(), effective_ttl.to_string());
        query_params.insert("X-Amz-SignedHeaders".to_string(), "host".to_string());
        if let Some(disp) = content_disposition.map(str::trim).filter(|s| !s.is_empty()) {
            query_params.insert("response-content-disposition".to_string(), disp.to_string());
        }

        let canonical_query = query_params
            .iter()
            .map(|(k, v)| format!("{}={}", aws_uri_encode(k, true), aws_uri_encode(v, true)))
            .collect::<Vec<_>>()
            .join("&");

        let canonical_headers = format!("host:{host}\n");
        let canonical_request = format!(
            "GET\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\nhost\nUNSIGNED-PAYLOAD"
        );
        let hashed_req = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{hashed_req}");
        let signing_key = derive_signing_key(
            &self.cfg.secret_access_key,
            &date_stamp,
            &self.cfg.region,
            "s3",
        )?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

        Ok(format!(
            "{}://{}{}?{canonical_query}&X-Amz-Signature={signature}",
            object_url.scheme(),
            host,
            canonical_uri
        ))
    }

    fn object_url(&self, key: &str) -> Url {
        let mut u = self.base_url.clone();
        let prefix = self.base_url.path().trim_end_matches('/');
        let encoded_key = aws_uri_encode(key, false);
        u.set_path(&format!("{prefix}/{}/{}", self.cfg.bucket, encoded_key));
        u
    }

    fn sign_request(
        &self,
        method: &str,
        key: &str,
        payload: &[u8],
    ) -> Result<(Url, String, String, String), BlobError> {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let url = self.object_url(key);
        let host = host_header_value(&url);
        let payload_hash = hex::encode(Sha256::digest(payload));

        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{method}\n{}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
            url.path()
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{req_hash}");
        let signing_key = derive_signing_key(
            &self.cfg.secret_access_key,
            &date_stamp,
            &self.cfg.region,
            "s3",
        )?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.cfg.access_key_id
        );
        Ok((url, amz_date, payload_hash, auth))
    }
}

#[async_trait]
impl BlobStore for S3BlobStore {
    async fn put(&self, key: &str, data: Bytes) -> Result<(), BlobError> {
        validate_storage_key(key)?;
        let (url, amz_date, payload_hash, auth) = self.sign_request("PUT", key, &data)?;
        let resp = self
            .client
            .put(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .body(data)
            .send()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(BlobError::Io(format!(
                "S3 PUT failed: HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Bytes>, BlobError> {
        validate_storage_key(key)?;
        let (url, amz_date, payload_hash, auth) = self.sign_request("GET", key, &[])?;
        let resp = self
            .client
            .get(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(BlobError::Io(format!(
                "S3 GET failed: HTTP {}",
                resp.status()
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        Ok(Some(bytes))
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        validate_storage_key(key)?;
        let (url, amz_date, payload_hash, auth) = self.sign_request("DELETE", key, &[])?;
        let resp = self
            .client
            .delete(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        if resp.status() != StatusCode::NOT_FOUND && !resp.status().is_success() {
            return Err(BlobError::Io(format!(
                "S3 DELETE failed: HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }

    async fn exists(&self, key: &str) -> Result<bool, BlobError> {
        Ok(self.size(key).await?.is_some())
    }

    async fn size(&self, key: &str) -> Result<Option<u64>, BlobError> {
        validate_storage_key(key)?;
        let (url, amz_date, payload_hash, auth) = self.sign_request("HEAD", key, &[])?;
        let resp = self
            .client
            .head(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .send()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Ok(None);
        }
        let len = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        Ok(Some(len))
    }

    async fn get_range(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<(Bytes, u64)>, BlobError> {
        validate_storage_key(key)?;
        let (url, amz_date, payload_hash, auth) = self.sign_request("GET", key, &[])?;
        let range_val = format!("bytes={start}-{end_inclusive}");
        let resp = self
            .client
            .get(url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header("authorization", auth)
            .header(reqwest::header::RANGE, range_val)
            .send()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(BlobError::Io(format!(
                "S3 ranged GET failed: HTTP {}",
                resp.status()
            )));
        }
        let total = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| {
                resp.headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0);
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| BlobError::Io(e.to_string()))?;
        let final_total = if total == 0 {
            bytes.len() as u64
        } else {
            total
        };
        Ok(Some((bytes, final_total)))
    }

    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
        content_disposition: Option<&str>,
    ) -> Result<Option<String>, BlobError> {
        Ok(Some(self.presign_url_at(
            key,
            ttl,
            content_disposition,
            Utc::now(),
        )?))
    }
}

fn host_header_value(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, BlobError> {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(key).map_err(|e| BlobError::Io(e.to_string()))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn derive_signing_key(
    secret: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Result<Vec<u8>, BlobError> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && b == b'/');
        if keep {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

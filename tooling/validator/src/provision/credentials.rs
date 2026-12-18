//! Credentials the kitchen fetches for itself (2026-12-15).
//!
//! An instance may name where a run's credentials come from, per `{{secret:NAME}}` placeholder:
//! `"credentials": {"Bearer": {"source": "google-adc"}}`. The kitchen then asks the source for a
//! value before every call, so a long run never outlives a token handed to it at the start (a
//! token supplied once expired in the middle of a live run and every later call was refused).
//! Each source caches its token and renews it before it expires. The first fetch happens before
//! any step, so a missing login stops the run before anything is created.
//!
//! Like an operator secret, a fetched token is effect-boundary configuration: it never becomes a
//! language value, a record, a trace entry or a receipt field.
//!
//! Sources:
//! - `google-adc` — Google Application Default Credentials: the file named by
//!   `GOOGLE_APPLICATION_CREDENTIALS`, else the gcloud ADC file
//!   (`~/.config/gcloud/application_default_credentials.json`), else the metadata server of the
//!   VM the run is on. File types `authorized_user` (a user login: refresh-token exchange) and
//!   `service_account` (a key: signed JWT exchange). Any other type is refused by name.
//! - `gcp-secret` (2026-12-17) — the latest version of a Secret Manager secret, read with the
//!   google-adc login: `{"source": "gcp-secret", "project": P, "secret": S}`. For a non-Google API
//!   whose token an operator keeps in Secret Manager (Grafana Cloud's access-policy tokens).

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value as J;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Where one named credential comes from.
pub trait Source: Send + Sync {
    /// A currently valid value (from the cache, or freshly fetched).
    fn token(&self) -> Result<String>;
    /// For report lines: the kind of source, never the value.
    fn describe(&self) -> String;
}

/// The instance's credential sources, by placeholder name. An instance with none gives none.
pub fn from_instance(instance: &J) -> Result<Vec<(String, Box<dyn Source>)>> {
    let Some(map) = instance.get("credentials") else { return Ok(vec![]) };
    let map = map.as_object().ok_or_else(|| anyhow!("instance `credentials` must be an object of NAME -> {{source}}"))?;
    map.iter()
        .map(|(name, spec)| {
            let source = spec.get("source").and_then(|s| s.as_str()).unwrap_or("");
            let s: Box<dyn Source> = match source {
                "google-adc" => Box::new(Cached::new("google-adc", Box::new(google_adc_fetch))),
                "gcp-secret" => {
                    let field = |k: &str| spec.get(k).and_then(|v| v.as_str()).map(String::from).ok_or_else(|| anyhow!("credentials `{name}`: gcp-secret needs `{k}`"));
                    let (project, secret) = (field("project")?, field("secret")?);
                    let adc = Cached::new("google-adc", Box::new(google_adc_fetch));
                    Box::new(Cached::new("gcp-secret", Box::new(move || gcp_secret_fetch(&adc, &project, &secret))))
                }
                other => bail!("credentials-source-unknown: `{other}` for {name} (known: google-adc, gcp-secret)"),
            };
            Ok((name.clone(), s))
        })
        .collect()
}

/// A fetched token and how long it lives.
pub struct Fetched {
    pub token: String,
    pub lives: Duration,
}

type Fetch = Box<dyn Fn() -> Result<Fetched> + Send + Sync>;

/// A source that caches its token and renews it when less than `RENEW_BEFORE` of its life is left.
pub struct Cached {
    kind: &'static str,
    fetch: Fetch,
    cache: Mutex<Option<(String, Instant)>>,
}

/// Renew this long before expiry, so a token never runs out during a call or a wait's poll.
const RENEW_BEFORE: Duration = Duration::from_secs(300);

impl Cached {
    pub fn new(kind: &'static str, fetch: Fetch) -> Self {
        Cached { kind, fetch, cache: Mutex::new(None) }
    }
}

impl Source for Cached {
    fn token(&self) -> Result<String> {
        let mut c = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((t, expires)) = c.as_ref() {
            if expires.saturating_duration_since(Instant::now()) > RENEW_BEFORE {
                return Ok(t.clone());
            }
        }
        let f = (self.fetch)().with_context(|| format!("credentials from {}", self.kind))?;
        *c = Some((f.token.clone(), Instant::now() + f.lives));
        Ok(f.token)
    }
    fn describe(&self) -> String {
        self.kind.to_string()
    }
}

// ---------------------------------------------------------------------------- gcp-secret

fn gcp_secret_fetch(adc: &Cached, project: &str, secret: &str) -> Result<Fetched> {
    let url = format!("https://secretmanager.googleapis.com/v1/projects/{project}/secrets/{secret}/versions/latest:access");
    let headers = vec![("Authorization".to_string(), format!("Bearer {}", adc.token()?))];
    let (status, body) = with_retries(&|| crate::interp::http_roundtrip("GET", &url, &headers, None))?;
    if status != 200 {
        bail!("Secret Manager answered {status} for {project}/{secret}");
    }
    secret_payload(&body).map(|token| Fetched { token, lives: Duration::from_secs(3600) })
}

/// The text of an `…:access` answer's `payload.data` (base64), trimmed.
pub fn secret_payload(body: &str) -> Result<String> {
    use base64::Engine;
    let v: J = serde_json::from_str(body).map_err(|e| anyhow!("Secret Manager answer is not JSON: {e}"))?;
    let data = v.pointer("/payload/data").and_then(|d| d.as_str()).ok_or_else(|| anyhow!("Secret Manager answer has no payload.data"))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| anyhow!("payload.data is not base64: {e}"))?;
    Ok(String::from_utf8(bytes).map_err(|_| anyhow!("the secret is not text"))?.trim().to_string())
}

// ---------------------------------------------------------------------------- google-adc

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const METADATA_TOKEN: &str = "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";

fn adc_file() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS") {
        if !p.is_empty() {
            return Some(p.into());
        }
    }
    let home = std::env::var("HOME").ok()?;
    let p = std::path::Path::new(&home).join(".config/gcloud/application_default_credentials.json");
    p.exists().then_some(p)
}

fn google_adc_fetch() -> Result<Fetched> {
    match adc_file() {
        Some(path) => {
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let creds: J = serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
            from_adc_json(&creds, &|url, form| post_form(url, form))
        }
        None => {
            let headers = vec![("Metadata-Flavor".to_string(), "Google".to_string())];
            let (status, body) = with_retries(&|| crate::interp::http_roundtrip("GET", METADATA_TOKEN, &headers, None))
                .map_err(|e| anyhow!("no ADC file and no metadata server ({e}); run `gcloud auth application-default login`"))?;
            if status != 200 {
                bail!("the metadata server answered {status} for a token");
            }
            parse_token_response(&body)
        }
    }
}

/// A token from an ADC file's contents. `post(url, form)` performs the token exchange (injected
/// so the logic is testable without Google).
pub fn from_adc_json(creds: &J, post: &dyn Fn(&str, &str) -> Result<(i128, String)>) -> Result<Fetched> {
    let field = |k: &str| creds.get(k).and_then(|v| v.as_str()).ok_or_else(|| anyhow!("ADC credentials have no `{k}`"));
    let kind = creds.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let (url, form) = match kind {
        "authorized_user" => {
            let url = creds.get("token_uri").and_then(|u| u.as_str()).unwrap_or(TOKEN_URI).to_string();
            let form = format!(
                "grant_type=refresh_token&client_id={}&client_secret={}&refresh_token={}",
                form_encode(field("client_id")?),
                form_encode(field("client_secret")?),
                form_encode(field("refresh_token")?)
            );
            (url, form)
        }
        "service_account" => {
            let url = creds.get("token_uri").and_then(|u| u.as_str()).unwrap_or(TOKEN_URI).to_string();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let jwt = service_account_jwt(field("client_email")?, field("private_key")?, &url, now)?;
            (url, format!("grant_type={}&assertion={jwt}", form_encode("urn:ietf:params:oauth:grant-type:jwt-bearer")))
        }
        other => bail!("credentials-unsupported: ADC type `{other}` (supported: authorized_user, service_account)"),
    };
    let (status, body) = with_retries(&|| post(&url, &form))?;
    if status != 200 {
        // The body of a refused exchange names the reason (e.g. invalid_grant: the login expired).
        bail!("the token endpoint answered {status}: {}", body.chars().take(200).collect::<String>());
    }
    parse_token_response(&body)
}

/// A token request repeated after a transient network failure or a 408/429/5xx answer
/// (2026-12-17: the token endpoint answered 503 once and a run stopped before its first step). A
/// token exchange changes nothing, so repeating it is safe. The last attempt's answer stands.
fn with_retries(call: &dyn Fn() -> Result<(i128, String)>) -> Result<(i128, String)> {
    let mut attempt = 1;
    loop {
        let r = call();
        let transient = match &r {
            Err(e) => crate::interp::transient_network(e).is_some(),
            Ok((s, _)) => matches!(*s, 408 | 429 | 500 | 502 | 503 | 504),
        };
        if !transient || attempt >= crate::interp::NETWORK_ATTEMPTS {
            return r;
        }
        crate::interp::network_sleep(attempt);
        attempt += 1;
    }
}

fn post_form(url: &str, form: &str) -> Result<(i128, String)> {
    let headers = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
    crate::interp::http_roundtrip("POST", url, &headers, Some(form))
}

fn parse_token_response(body: &str) -> Result<Fetched> {
    let v: J = serde_json::from_str(body).map_err(|e| anyhow!("token response is not JSON: {e}"))?;
    let token = v.get("access_token").and_then(|t| t.as_str()).ok_or_else(|| anyhow!("token response has no `access_token`"))?.to_string();
    let secs = v.get("expires_in").and_then(|e| e.as_u64()).unwrap_or(3600);
    Ok(Fetched { token, lives: Duration::from_secs(secs) })
}

/// The signed assertion a service account key exchanges for a token (RFC 7523): RS256 over
/// `{iss, scope, aud, iat, exp}`, one hour.
pub fn service_account_jwt(email: &str, private_key_pem: &str, aud: &str, now: u64) -> Result<String> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = b64.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = serde_json::json!({ "iss": email, "scope": SCOPE, "aud": aud, "iat": now, "exp": now + 3600 });
    let signing_input = format!("{header}.{}", b64.encode(claims.to_string()));
    let der = pem_body(private_key_pem)?;
    let key = ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|e| anyhow!("service account private key: {e}"))?;
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), signing_input.as_bytes(), &mut sig)
        .map_err(|e| anyhow!("signing the assertion: {e}"))?;
    Ok(format!("{signing_input}.{}", b64.encode(sig)))
}

fn pem_body(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let b: String = pem.lines().filter(|l| !l.starts_with("-----")).map(str::trim).collect();
    base64::engine::general_purpose::STANDARD.decode(b).map_err(|e| anyhow!("private key is not PEM: {e}"))
}

fn form_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn a_cached_source_fetches_once_and_renews_near_expiry() {
        let n = Arc::new(AtomicU64::new(0));
        let n2 = n.clone();
        let long = Cached::new("t", Box::new(move || {
            Ok(Fetched { token: format!("t{}", n2.fetch_add(1, Ordering::SeqCst)), lives: Duration::from_secs(3600) })
        }));
        assert_eq!(long.token().unwrap(), "t0");
        assert_eq!(long.token().unwrap(), "t0", "cached");
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let m = Arc::new(AtomicU64::new(0));
        let m2 = m.clone();
        let short = Cached::new("t", Box::new(move || {
            Ok(Fetched { token: format!("s{}", m2.fetch_add(1, Ordering::SeqCst)), lives: Duration::from_secs(60) })
        }));
        assert_eq!(short.token().unwrap(), "s0");
        assert_eq!(short.token().unwrap(), "s1", "less than five minutes left: renewed");
    }

    #[test]
    fn a_failing_fetch_is_an_error_naming_the_source() {
        let src = Cached::new("google-adc", Box::new(|| Err(anyhow!("no login"))));
        let e = src.token().unwrap_err();
        assert!(format!("{e:#}").contains("google-adc") && format!("{e:#}").contains("no login"), "{e:#}");
    }

    #[test]
    fn an_authorized_user_file_exchanges_its_refresh_token() {
        let creds = serde_json::json!({ "type": "authorized_user", "client_id": "id", "client_secret": "s/x", "refresh_token": "r t" });
        let seen = Mutex::new(String::new());
        let post = |url: &str, form: &str| -> Result<(i128, String)> {
            *seen.lock().unwrap() = format!("{url} {form}");
            Ok((200, r#"{"access_token":"ya29.x","expires_in":1800}"#.into()))
        };
        let f = from_adc_json(&creds, &post).unwrap();
        assert_eq!(f.token, "ya29.x");
        assert_eq!(f.lives, Duration::from_secs(1800));
        let s = seen.lock().unwrap().clone();
        assert!(s.starts_with(TOKEN_URI), "{s}");
        assert!(s.contains("grant_type=refresh_token") && s.contains("client_secret=s%2Fx") && s.contains("refresh_token=r%20t"), "{s}");
    }

    #[test]
    fn a_refused_exchange_names_the_endpoints_reason() {
        let creds = serde_json::json!({ "type": "authorized_user", "client_id": "i", "client_secret": "s", "refresh_token": "r" });
        let post = |_: &str, _: &str| -> Result<(i128, String)> { Ok((400, r#"{"error":"invalid_grant"}"#.into())) };
        let e = from_adc_json(&creds, &post).err().unwrap().to_string();
        assert!(e.contains("400") && e.contains("invalid_grant"), "{e}");
    }

    #[test]
    fn a_token_endpoint_that_answers_503_is_asked_again() {
        let creds = serde_json::json!({ "type": "authorized_user", "client_id": "i", "client_secret": "s", "refresh_token": "r" });
        let n = std::sync::atomic::AtomicU32::new(0);
        let post = |_: &str, _: &str| -> Result<(i128, String)> {
            Ok(if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { (503, r#"{"error":"internal_failure"}"#.into()) }
               else { (200, r#"{"access_token":"ya29.y","expires_in":60}"#.into()) })
        };
        crate::interp::network_sleep_off(true);
        let f = from_adc_json(&creds, &post);
        crate::interp::network_sleep_off(false);
        assert_eq!(f.unwrap().token, "ya29.y");
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_gcp_secret_source_is_named_and_reads_payload_text() {
        assert_eq!(secret_payload(r#"{"name":"x","payload":{"data":"IHRvay0xMjMK"}}"#).unwrap(), "tok-123");
        let inst = serde_json::json!({ "credentials": { "grafana": { "source": "gcp-secret", "project": "p", "secret": "s" } } });
        let s = from_instance(&inst).unwrap();
        assert_eq!((s[0].0.as_str(), s[0].1.describe()), ("grafana", "gcp-secret".to_string()));
        let bad = serde_json::json!({ "credentials": { "grafana": { "source": "gcp-secret", "project": "p" } } });
        assert!(from_instance(&bad).is_err());
    }

    #[test]
    fn other_adc_types_are_refused_by_name() {
        let post = |_: &str, _: &str| -> Result<(i128, String)> { unreachable!() };
        let e = from_adc_json(&serde_json::json!({ "type": "external_account" }), &post).err().unwrap().to_string();
        assert!(e.starts_with("credentials-unsupported") && e.contains("external_account"), "{e}");
    }

    #[test]
    fn instance_sources_are_named_and_unknown_ones_refused() {
        let inst = serde_json::json!({ "credentials": { "Bearer": { "source": "google-adc" } } });
        let s = from_instance(&inst).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "Bearer");
        assert_eq!(s[0].1.describe(), "google-adc");
        assert!(from_instance(&serde_json::json!({})).unwrap().is_empty());
        let bad = serde_json::json!({ "credentials": { "Bearer": { "source": "carrier-pigeon" } } });
        let e = from_instance(&bad).err().unwrap().to_string();
        assert!(e.starts_with("credentials-source-unknown"), "{e}");
    }
}

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    time::Duration,
};

const AUTHORIZE_URL: &str = "https://login.xero.com/identity/connect/authorize";
const TOKEN_URL: &str = "https://identity.xero.com/connect/token";
const CONNECTIONS_URL: &str = "https://api.xero.com/connections";
const API: &str = "https://api.xero.com/api.xro/2.0";
const SCOPE: &str = "offline_access accounting.invoices accounting.contacts accounting.attachments accounting.banktransactions.read";
// Xero accepts http://localhost as a redirect URI but not http://127.0.0.1. The app in the Xero
// developer portal MUST list exactly this address.
pub const REDIRECT_URI: &str = "http://localhost:8917/callback";
pub const APPS_URL: &str = "https://developer.xero.com/app/manage";
const LISTEN: &str = "127.0.0.1:8917";

#[derive(Serialize, Deserialize)]
struct Credentials {
    companies: Vec<Company>,
}

#[derive(Serialize, Deserialize)]
pub struct Company {
    pub name: String,
    pub client_id: String,
    pub tenant_id: String,
    refresh_token: String,
}

pub struct Xero {
    pub company: String,
    http: Client,
    token: String,
    tenant_id: String,
}

fn credentials_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| anyhow!("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".config/payup/credentials.json"))
}

// The refresh token is the long-lived credential, so the file is 0600 under a 0700 directory. It is
// written to a temp file and renamed over the target, so a crash cannot leave the only copy empty.
fn write_credentials(credentials: &Credentials) -> Result<()> {
    let path = credentials_path()?;
    let dir = path.parent().expect("credentials path has a parent");
    let tmp = dir.join(format!("credentials.{}.tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&serde_json::to_vec(credentials)?)?;
        f.sync_all()?;
        fs::rename(&tmp, &path)?;
        Ok(())
    })()
    .with_context(|| format!("writing {}", path.display()));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// Xero replaces the refresh token on each use. The lock makes a second payup process wait, so that
// it reads the token this one stores and not the one this one spends.
fn lock_credentials() -> Result<fs::File> {
    let path = credentials_path()?.with_file_name("lock");
    let dir = path.parent().expect("lock path has a parent");
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("securing {}", dir.display()))?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    lock.lock().with_context(|| format!("locking {}", path.display()))?;
    Ok(lock)
}

fn read_file() -> Result<Option<Vec<u8>>> {
    let path = credentials_path()?;
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The companies that are signed in.
pub fn companies() -> Result<Vec<Company>> {
    let companies = stored_companies()?;
    if companies.is_empty() {
        bail!("not signed in; run `payup login`");
    }
    Ok(companies)
}

fn stored_companies() -> Result<Vec<Company>> {
    match read_file()? {
        Some(bytes) => parse_companies(&bytes)
            .with_context(|| format!("{} is damaged; correct it, or delete it and sign in to every company again", credentials_path().unwrap_or_default().display())),
        None => Ok(Vec::new()),
    }
}

// A file from before payup supported several companies holds one sign-in without a company name, so
// a new sign-in replaces it. Any other file that does not parse can still hold good sign-ins.
fn parse_companies(bytes: &[u8]) -> Result<Vec<Company>> {
    let value: Value = serde_json::from_slice(bytes)?;
    if value.get("companies").is_none() && ["client_id", "tenant_id", "refresh_token"].iter().all(|key| value[key].is_string()) {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_value::<Credentials>(value)?.companies)
}

// A search by name gives a plausible result in the wrong company, so payup never picks one of several.
fn select(companies: &[Company], wanted: Option<&str>) -> Result<usize> {
    let listed = || companies.iter().map(|c| format!("{}  {}", c.name, c.tenant_id)).collect::<Vec<_>>().join("\n");
    let Some(wanted) = wanted else {
        return match companies.len() {
            0 => bail!("not signed in; run `payup login`"),
            1 => Ok(0),
            n => bail!("{n} companies are signed in; pass --company with one of these names or ids:\n{}", listed()),
        };
    };
    let matches: Vec<usize> = (0..companies.len())
        .filter(|&i| companies[i].tenant_id == wanted || companies[i].name.to_lowercase() == wanted.to_lowercase())
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => bail!("no signed-in company is named \"{wanted}\"; the signed-in companies are:\n{}", listed()),
        _ => bail!("more than one signed-in company is named \"{wanted}\"; pass its id:\n{}", listed()),
    }
}

/// The company that a new sign-in renews: the one named, or the only one there is.
pub fn company_to_renew(wanted: Option<&str>) -> Result<Option<Company>> {
    let mut companies = stored_companies()?;
    if wanted.is_none() && companies.len() != 1 {
        return Ok(None);
    }
    let index = select(&companies, wanted)?;
    Ok(Some(companies.swap_remove(index)))
}

pub fn open_in_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(url).status();
}

fn http_client() -> Result<Client> {
    Ok(Client::builder().timeout(Duration::from_secs(60)).build()?)
}

fn body_of(response: reqwest::blocking::Response, what: &str) -> Result<String> {
    let status = response.status();
    let body = response.text().unwrap_or_default();
    if !status.is_success() {
        bail!("{what} failed: HTTP {status}\n{body}");
    }
    Ok(body)
}

struct Tokens {
    access: String,
    refresh: String,
}

fn request_tokens(http: &Client, form: &[(&str, &str)], what: &str) -> Result<Tokens> {
    let response = http
        .post(TOKEN_URL)
        .header("Accept", "application/json")
        .form(form)
        .send()
        .with_context(|| what.to_string())?;
    let body: Value = serde_json::from_str(&body_of(response, what)?)?;
    let field = |key: &str| {
        body[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("the Xero token response has no {key}"))
    };
    Ok(Tokens { access: field("access_token")?, refresh: field("refresh_token")? })
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 48];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("reading /dev/urandom")?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

// Waits for Xero's redirect on the loopback address and returns the authorisation code.
fn receive_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().context("waiting for Xero's redirect")?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut request_line = String::new();
        if BufReader::new((&stream).take(8192)).read_line(&mut request_line).is_err() {
            continue;
        }
        let target = request_line.split_whitespace().nth(1).unwrap_or("");
        let Ok(url) = reqwest::Url::parse(&format!("http://localhost{target}")) else {
            continue;
        };
        if url.path() != "/callback" {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let param = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
        // Any local page can call this address, so a request without this sign-in's state is ignored.
        if param("state").as_deref() != Some(state) {
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let outcome = match (param("error"), param("code")) {
            (Some(error), _) => Err(anyhow!(
                "Xero refused the sign-in: {}",
                error.chars().filter(|c| !c.is_control()).collect::<String>()
            )),
            (None, Some(code)) => Ok(code),
            (None, None) => Err(anyhow!("the sign-in response has no code")),
        };
        let page = if outcome.is_ok() { "payup received the sign-in. Return to the terminal." } else { "payup sign-in failed. See the terminal." };
        stream.write_all(
            format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes(),
        )?;
        return outcome;
    }
}

fn tenant(http: &Client, access_token: &str) -> Result<(String, String)> {
    let response = http
        .get(CONNECTIONS_URL)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .send()
        .context("listing Xero connections")?;
    let connections: Value = serde_json::from_str(&body_of(response, "Xero connections request")?)?;
    let organisations: Vec<&Value> = connections
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["tenantType"] == "ORGANISATION")
        .collect();
    match organisations.as_slice() {
        [one] => {
            let id = one["tenantId"].as_str().ok_or_else(|| anyhow!("the Xero connection has no tenantId"))?;
            let name = one["tenantName"].as_str().unwrap_or(id);
            Ok((id.to_string(), name.chars().filter(|c| !c.is_control()).collect()))
        }
        [] => bail!("the sign-in connected no organisation"),
        many => bail!("the sign-in connected {} organisations; payup needs a separate Xero app for each company", many.len()),
    }
}

/// Signs in through the browser with the PKCE flow, then stores the company or replaces its sign-in.
/// With `expected`, a sign-in to any other company is refused.
pub fn login(client_id: &str, expected: Option<&Company>) -> Result<String> {
    let http = http_client()?;
    let verifier = random_token()?;
    let state = random_token()?;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let listener = TcpListener::bind(LISTEN).with_context(|| format!("listening on {LISTEN}"))?;
    let url = reqwest::Url::parse_with_params(
        AUTHORIZE_URL,
        &[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", REDIRECT_URI),
            ("scope", SCOPE),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    )?;
    println!("Open this address in your browser and approve the connection:\n{url}");
    open_in_browser(url.as_str());
    let code = receive_code(&listener, &state)?;
    let tokens = request_tokens(
        &http,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", &code),
            ("redirect_uri", REDIRECT_URI),
            ("code_verifier", &verifier),
        ],
        "Xero token request",
    )?;
    let (tenant_id, tenant_name) = tenant(&http, &tokens.access)?;
    if let Some(expected) = expected.filter(|c| c.tenant_id != tenant_id) {
        bail!("the sign-in connected {tenant_name}, not {}; nothing was stored. To add {tenant_name}, run `payup login` without --company", expected.name);
    }
    let _lock = lock_credentials()?;
    let mut companies = stored_companies()?;
    companies.retain(|c| c.tenant_id != tenant_id);
    companies.push(Company {
        name: tenant_name.clone(),
        client_id: client_id.to_string(),
        tenant_id,
        refresh_token: tokens.refresh,
    });
    write_credentials(&Credentials { companies })?;
    Ok(tenant_name)
}

impl Xero {
    pub fn connect(company: Option<&str>) -> Result<Self> {
        let _lock = lock_credentials()?;
        let mut companies = companies()?;
        let index = select(&companies, company)?;
        let http = http_client()?;
        let tokens = request_tokens(
            &http,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &companies[index].client_id),
                ("refresh_token", &companies[index].refresh_token),
            ],
            "Xero token refresh",
        )
        .with_context(|| format!("signing in to {} failed; if this persists, run `payup login --company {}`", companies[index].name, companies[index].tenant_id))?;
        // Xero replaces the refresh token on each use, so the new one MUST be stored before any call.
        companies[index].refresh_token = tokens.refresh;
        let (company, tenant_id) = (companies[index].name.clone(), companies[index].tenant_id.clone());
        write_credentials(&Credentials { companies })?;
        Ok(Self { company, http, token: tokens.access, tenant_id })
    }

    fn request(&self, builder: RequestBuilder) -> RequestBuilder {
        builder
            .bearer_auth(&self.token)
            .header("xero-tenant-id", &self.tenant_id)
            .header("Accept", "application/json")
    }

    pub fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .request(self.http.get(format!("{API}{path}")).query(query))
            .send()
            .with_context(|| format!("GET {path}"))?;
        Ok(serde_json::from_str(&body_of(response, &format!("GET {path}"))?)?)
    }

    pub fn pdf(&self, invoice_id: &str) -> Result<Vec<u8>> {
        let response = self
            .http
            .get(format!("{API}/Invoices/{invoice_id}"))
            .bearer_auth(&self.token)
            .header("xero-tenant-id", &self.tenant_id)
            .header("Accept", "application/pdf")
            .send()
            .context("downloading the PDF")?;
        let status = response.status();
        let bytes = response.bytes().context("downloading the PDF")?.to_vec();
        if !status.is_success() {
            bail!("downloading the PDF failed: HTTP {status}\n{}", String::from_utf8_lossy(&bytes));
        }
        if !bytes.starts_with(b"%PDF") {
            bail!("Xero did not return a PDF for {invoice_id}");
        }
        Ok(bytes)
    }

    // MUST NOT be retried automatically: a request that timed out can still have reached Xero, and
    // a second one creates a second invoice.
    pub fn put(&self, path: &str, body: &Value) -> Result<Value> {
        let response = self
            .request(self.http.put(format!("{API}{path}")).json(body))
            .send()
            .with_context(|| format!("PUT {path}"))?;
        Ok(serde_json::from_str(&body_of(response, &format!("PUT {path}"))?)?)
    }

    pub fn attach(&self, invoice_id: &str, file_name: &str, bytes: Vec<u8>) -> Result<()> {
        let mut url = reqwest::Url::parse(API)?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("the Xero API URL cannot take a path"))?
            .extend(["Invoices", invoice_id, "Attachments", file_name]);
        let response = self
            .request(self.http.put(url).query(&[("IncludeOnline", "true")]))
            .header("Content-Type", "application/octet-stream")
            .body(bytes)
            .send()
            .with_context(|| format!("attaching {file_name}"))?;
        body_of(response, &format!("attaching {file_name}")).map(|_| ())
    }

    // MUST NOT be retried automatically: a request that timed out can still have reached Xero, and
    // a second one sends a second email.
    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let response = self
            .request(self.http.post(format!("{API}{path}")).json(body))
            .send()
            .with_context(|| format!("POST {path}"))?;
        let body = body_of(response, &format!("POST {path}"))?;
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&body)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn company(name: &str, tenant_id: &str) -> Company {
        Company { name: name.into(), client_id: "app".into(), tenant_id: tenant_id.into(), refresh_token: "token".into() }
    }

    #[test]
    fn one_company_needs_no_name_but_a_wrong_name_still_fails() {
        let one = [company("Acme Pty Ltd", "t1")];
        assert_eq!(select(&one, None).unwrap(), 0);
        assert!(select(&one, Some("Other")).is_err());
        assert!(select(&[], None).is_err());
    }

    #[test]
    fn a_sign_in_replaces_an_old_file_but_not_a_damaged_one() {
        assert!(parse_companies(br#"{"client_id":"a","tenant_id":"b","refresh_token":"c"}"#).unwrap().is_empty());
        assert!(parse_companies(br#"{"companies":[{"name":"Acme"}]}"#).is_err());
        assert!(parse_companies(br#"{"refresh_token":"c"}"#).is_err());
        assert!(parse_companies(b"{").is_err());
        let good = br#"{"companies":[{"name":"Acme","client_id":"a","tenant_id":"b","refresh_token":"c"}]}"#;
        assert_eq!(parse_companies(good).unwrap().len(), 1);
    }

    #[test]
    fn several_companies_need_an_exact_name_or_id() {
        let all = [company("Acme Pty Ltd", "t1"), company("Acme Holdings", "t2"), company("Demo", "t3"), company("Demo", "t4")];
        assert!(select(&all, None).is_err());
        assert!(select(&all, Some("Acme")).is_err());
        assert_eq!(select(&all, Some("acme holdings")).unwrap(), 1);
        assert!(select(&all, Some("Demo")).is_err());
        assert_eq!(select(&all, Some("t4")).unwrap(), 3);
    }
}

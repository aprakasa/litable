//! Cloudflare D1 databases, read through Cloudflare's HTTP API.
//!
//! A client only sends statements that read, whatever the API token allows,
//! unless it was made to write.

use std::{
    fmt,
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rusqlite::types::Value;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value as Json, json};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

use super::{CancelToken, sql};
use crate::i18n::tr;

/// D1 stops a query after 30 seconds, so a longer wait means something is wrong.
const TIMEOUT: Duration = Duration::from_secs(60);
/// How often a waiting request checks whether it was cancelled.
const CANCEL_CHECK: Duration = Duration::from_millis(50);
/// D1 returns at most 50 MB; as JSON, that can take several times the space.
const MAX_RESPONSE: u64 = 512 * 1024 * 1024;
/// Cloudflare's code for a token that is wrong or lacks a permission.
const AUTHENTICATION_ERROR: i64 = 10_000;

/// An API token. It never shows up in logs or error messages.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken(Arc<str>);

impl ApiToken {
    pub fn new(token: &str) -> Self {
        Self(token.trim().into())
    }

    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiToken(…)")
    }
}

/// Which database, without the token. This is what the settings remember.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub account: String,
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub address: Address,
    pub token: ApiToken,
}

/// The rows of one statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub columns: Vec<String>,
    /// Numbers above 2^53 are rounded by Cloudflare, and `3.0` arrives as `3`.
    pub rows: Vec<Vec<Value>>,
    /// The rows D1 had to scan, which is what Cloudflare bills.
    pub rows_read: u64,
    /// The rows written, including those changed by triggers and foreign keys.
    pub changes: u64,
}

/// A change was sent, but nobody knows whether it was made.
///
/// D1 can finish a change after the connection is lost, so sending it again
/// could make it twice.
#[derive(Debug)]
pub struct Uncertain;

impl fmt::Display for Uncertain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&tr!("d1.uncertain"))
    }
}

impl std::error::Error for Uncertain {}

pub struct Client {
    remote: Remote,
    writes: bool,
    cancel: CancelToken,
}

impl Client {
    /// `writes` allows statements that change the database.
    pub fn new(remote: Remote, writes: bool) -> Self {
        Self {
            remote,
            writes,
            cancel: CancelToken::default(),
        }
    }

    pub(super) fn set_cancel(&mut self, cancel: CancelToken) {
        self.cancel = cancel;
    }

    pub fn query(&self, sql: &str, parameters: &[Value]) -> Result<Answer> {
        let answers = self.batch(&[(sql, parameters.to_vec())])?;
        answers
            .into_iter()
            .next()
            .with_context(|| tr!("d1.unexpected"))
    }

    /// Runs several statements in one request.
    pub fn batch(&self, statements: &[(&str, Vec<Value>)]) -> Result<Vec<Answer>> {
        let writes = !statements.iter().all(|(sql, _)| sql::only_reads(sql));
        ensure!(self.writes || !writes, tr!("d1.locked"));
        let batch = statements
            .iter()
            .map(|(sql, parameters)| {
                let parameters: Vec<_> = parameters.iter().map(parameter).collect::<Result<_>>()?;
                Ok(json!({ "sql": sql, "params": parameters }))
            })
            .collect::<Result<Vec<_>>>()?;
        let Address { account, id, .. } = &self.remote.address;
        let results: Vec<StatementResult> = request(
            &self.remote.token,
            &format!("accounts/{account}/d1/database/{id}/raw"),
            Some(json!({ "batch": batch })),
            writes,
            &self.cancel,
        )?;
        ensure!(results.len() == statements.len(), tr!("d1.unexpected"));
        Ok(results
            .into_iter()
            .map(|result| Answer {
                columns: result.results.columns,
                rows: result
                    .results
                    .rows
                    .into_iter()
                    .map(|row| row.into_iter().map(value).collect())
                    .collect(),
                rows_read: result.meta.rows_read as u64,
                changes: result.meta.changes as u64,
            })
            .collect())
    }
}

/// A database as shown in the list to choose from.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Listed {
    pub uuid: String,
    pub name: String,
    #[serde(default)]
    pub file_size: Option<f64>,
}

/// Every D1 database in an account.
pub fn list(account: &str, token: &ApiToken) -> Result<Vec<Listed>> {
    ensure!(is_account_id(account), tr!("d1.invalid_account"));
    let mut databases: Vec<Listed> = request(
        token,
        &format!("accounts/{account}/d1/database?per_page=10000"),
        None,
        false,
        &CancelToken::default(),
    )?;
    databases.sort_by_key(|database| database.name.to_lowercase());
    Ok(databases)
}

/// Account IDs are 32 hexadecimal digits. Checking this keeps other text, such
/// as a token pasted into the wrong box, out of the address of the request.
pub fn is_account_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Deserialize)]
struct Response {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiError>,
    #[serde(default)]
    result: Json,
}

#[derive(Deserialize)]
struct ApiError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct StatementResult {
    #[serde(default)]
    meta: Meta,
    #[serde(default)]
    results: Rows,
}

#[derive(Default, Deserialize)]
struct Meta {
    #[serde(default)]
    rows_read: f64,
    #[serde(default)]
    changes: f64,
}

#[derive(Default, Deserialize)]
struct Rows {
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    rows: Vec<Vec<Json>>,
}

/// Sends a request, and gives up as soon as `cancel` is used.
///
/// The request itself cannot be taken back, so it is left to finish on its own.
/// With `writes`, errors say so when the change may have been made anyway.
fn request<T: DeserializeOwned>(
    token: &ApiToken,
    path: &str,
    body: Option<Json>,
    writes: bool,
    cancel: &CancelToken,
) -> Result<T> {
    let url = format!("{}/{path}", address::api());
    let token = token.clone();
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("d1-request".into())
        .spawn(move || _ = sender.send(send(&url, &token, body)))?;
    // For errors after which the change may have been made.
    let unsure = |error: anyhow::Error| match writes {
        true => error.context(Uncertain),
        false => error,
    };
    let (status, body) = loop {
        if cancel.is_cancelled() {
            return Err(unsure(anyhow!(tr!("error.cancelled"))));
        }
        match receiver.recv_timeout(CANCEL_CHECK) {
            Ok(Ok(response)) => break response,
            Ok(Err(error)) => {
                let sent = !never_sent(&error);
                let error = anyhow::Error::new(error).context(tr!("d1.unreachable"));
                return Err(if sent { unsure(error) } else { error });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(unsure(anyhow!(tr!("d1.unexpected"))));
            }
        }
    };
    let response: Option<Response> = serde_json::from_slice(&body).ok();
    let errors = response.as_ref().map_or(&[][..], |answer| &answer.errors);
    if matches!(status, 401 | 403)
        || errors
            .iter()
            .any(|error| error.code == AUTHENTICATION_ERROR)
    {
        bail!(match writes {
            true => tr!("d1.unauthorized_write"),
            false => tr!("d1.unauthorized"),
        });
    }
    if !errors.is_empty() {
        let messages: Vec<_> = errors.iter().map(|error| error.message.as_str()).collect();
        let error = anyhow!(messages.join("; "));
        // Other errors mean that the statement was refused.
        return Err(if status >= 500 { unsure(error) } else { error });
    }
    let result = response
        .filter(|response| response.success)
        .with_context(|| tr!("d1.unexpected_status", status = status))
        .map_err(unsure)?
        .result;
    serde_json::from_value(result)
        .with_context(|| tr!("d1.unexpected"))
        .map_err(unsure)
}

/// Whether the connection failed before anything reached Cloudflare.
fn never_sent(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect) => true,
        ureq::Error::Io(error) => error.kind() == std::io::ErrorKind::ConnectionRefused,
        _ => false,
    }
}

fn send(url: &str, token: &ApiToken, body: Option<Json>) -> Result<(u16, Vec<u8>), ureq::Error> {
    let authorization = format!("Bearer {}", token.reveal());
    let agent = agent();
    let mut response = match body {
        Some(body) => agent
            .post(url)
            .header("Authorization", authorization)
            .send_json(body)?,
        None => agent
            .get(url)
            .header("Authorization", authorization)
            .call()?,
    };
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()?;
    Ok((response.status().as_u16(), body))
}

fn agent() -> Agent {
    let provider = if cfg!(target_os = "linux") {
        TlsProvider::Rustls
    } else {
        TlsProvider::NativeTls
    };
    Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        // Cloudflare explains errors in the body.
        .http_status_as_error(false)
        // A redirect could send the token somewhere else.
        .max_redirects(0)
        .user_agent(concat!("litable/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            TlsConfig::builder()
                .provider(provider)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent()
}

fn parameter(value: &Value) -> Result<Json> {
    Ok(match value {
        Value::Null => Json::Null,
        // As text, large numbers survive; SQLite converts them where needed.
        Value::Integer(value) => value.to_string().into(),
        Value::Real(value) => super::value::format_real(*value).into(),
        Value::Text(text) => text.clone().into(),
        Value::Blob(_) => bail!(tr!("d1.unexpected")),
    })
}

fn value(json: Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(value) => Value::Integer(value.into()),
        Json::Number(number) => match number.as_i64() {
            Some(value) => Value::Integer(value),
            None => Value::Real(number.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(text) => Value::Text(text),
        // D1 sends a BLOB as an array of its bytes.
        Json::Array(bytes) => Value::Blob(
            bytes
                .iter()
                .filter_map(|byte| u8::try_from(byte.as_u64()?).ok())
                .collect(),
        ),
        Json::Object(_) => Value::Text(json.to_string()),
    }
}

mod address {
    #[cfg(not(any(test, feature = "driver")))]
    pub fn api() -> String {
        "https://api.cloudflare.com/client/v4".into()
    }

    /// Automated sessions never talk to Cloudflare, only to a local stand-in.
    #[cfg(all(feature = "driver", not(test)))]
    pub fn api() -> String {
        std::env::var("LITABLE_D1_API").unwrap_or_else(|_| "http://127.0.0.1:1".into())
    }

    #[cfg(test)]
    pub fn api() -> String {
        super::testing::API.with_borrow(Clone::clone)
    }
}

/// A stand-in for Cloudflare that answers from a SQLite database in memory.
#[cfg(test)]
pub mod testing {
    use std::{
        cell::RefCell,
        io::{BufRead as _, BufReader, Read as _, Write as _},
        net::{TcpListener, TcpStream},
        sync::Mutex,
    };

    use rusqlite::{Connection, params_from_iter, types::ValueRef};

    use super::*;

    pub const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
    pub const TOKEN: &str = "correct-token";

    thread_local! {
        pub static API: RefCell<String> = const { RefCell::new(String::new()) };
    }

    pub struct FakeCloudflare {
        connection: Arc<Mutex<Connection>>,
        /// Every statement received, in order.
        pub statements: Arc<Mutex<Vec<String>>>,
    }

    impl FakeCloudflare {
        /// Starts the server; this thread then uses it instead of Cloudflare.
        pub fn start(sql: &str) -> Self {
            let connection = Connection::open_in_memory().unwrap();
            connection.execute_batch(sql).unwrap();
            let connection = Arc::new(Mutex::new(connection));
            let database = connection.clone();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            API.set(format!("http://{}", listener.local_addr().unwrap()));
            let statements = Arc::new(Mutex::new(Vec::new()));
            let log = statements.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    _ = handle(&stream.unwrap(), &database.lock().unwrap(), &log);
                }
            });
            Self {
                connection,
                statements,
            }
        }

        /// Changes the database, as somebody else would.
        pub fn execute(&self, sql: &str) {
            self.connection.lock().unwrap().execute_batch(sql).unwrap();
        }

        /// The first value of a query, straight from the database.
        pub fn text(&self, sql: &str) -> String {
            let connection = self.connection.lock().unwrap();
            connection.query_row(sql, [], |row| row.get(0)).unwrap()
        }

        pub fn remote() -> Remote {
            Remote {
                address: Address {
                    account: ACCOUNT.into(),
                    id: "shop-id".into(),
                    name: "shop".into(),
                },
                token: ApiToken::new(TOKEN),
            }
        }
    }

    fn handle(
        mut stream: &TcpStream,
        connection: &Connection,
        log: &Mutex<Vec<String>>,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if line.trim().is_empty() {
                break;
            }
            lines.push(line.trim().to_string());
        }
        let header = |name: &str| {
            lines.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        let length = header("content-length").map_or(0, |length| length.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;

        let path = lines[0].split(' ').nth(1).unwrap_or_default();
        let (status, answer) = if header("authorization") != Some(&format!("Bearer {TOKEN}")) {
            (403, failure(AUTHENTICATION_ERROR, "Authentication error"))
        } else if path.starts_with(&format!("/accounts/{ACCOUNT}/d1/database?")) {
            let databases = json!([
                { "uuid": "shop-id", "name": "shop", "file_size": 20480 },
                { "uuid": "blog-id", "name": "Blog", "file_size": 4096 },
            ]);
            (200, success(&databases))
        } else if path == format!("/accounts/{ACCOUNT}/d1/database/shop-id/raw") {
            let body: Json = serde_json::from_slice(&body)?;
            let results: rusqlite::Result<Vec<Json>> = body["batch"]
                .as_array()
                .unwrap()
                .iter()
                .map(|statement| run(connection, statement, log))
                .collect();
            let lost = body.to_string().contains("lose the answer");
            match results {
                Ok(_) if lost => (500, failure(7500, "Internal error")),
                Ok(results) => (200, success(&Json::Array(results))),
                Err(error) => (400, failure(7500, &error.to_string())),
            }
        } else {
            (404, failure(7404, "The database does not exist"))
        };
        let answer = answer.to_string();
        write!(
            stream,
            "HTTP/1.1 {status} Answer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        )
    }

    fn success(result: &Json) -> Json {
        json!({ "success": true, "errors": [], "messages": [], "result": result })
    }

    fn failure(code: i64, message: &str) -> Json {
        let errors = json!([{ "code": code, "message": message }]);
        json!({ "success": false, "errors": errors, "messages": [], "result": null })
    }

    fn run(
        connection: &Connection,
        statement: &Json,
        log: &Mutex<Vec<String>>,
    ) -> rusqlite::Result<Json> {
        let sql = statement["sql"].as_str().unwrap();
        log.lock().unwrap().push(sql.to_string());
        let mut prepared = connection.prepare(sql)?;
        let columns: Vec<_> = prepared.column_names().map(|name| json!(name)).collect();
        let parameters: Vec<_> = statement["params"]
            .as_array()
            .unwrap()
            .iter()
            .map(|parameter| parameter.as_str().map(str::to_string))
            .collect();
        let mut rows = Vec::new();
        let mut cursor = prepared.query(params_from_iter(parameters))?;
        while let Some(row) = cursor.next()? {
            let row: Vec<_> = (0..columns.len())
                .map(|ix| {
                    row.get_ref(ix).map(|value| match value {
                        ValueRef::Null => Json::Null,
                        // JavaScript only has 64-bit floating point numbers.
                        ValueRef::Integer(value) => json!(value as f64 as i64),
                        ValueRef::Real(value) if value.fract() == 0. => json!(value as i64),
                        ValueRef::Real(value) => json!(value),
                        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                        ValueRef::Blob(bytes) => json!(bytes),
                    })
                })
                .collect::<rusqlite::Result<_>>()?;
            rows.push(row);
        }
        drop(cursor);
        let changes = match prepared.readonly() {
            true => 0,
            false => connection.changes(),
        };
        Ok(json!({
            "success": true,
            "meta": { "rows_read": rows.len(), "duration": 0.1, "changes": changes },
            "results": { "columns": columns, "rows": rows },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        testing::{ACCOUNT, FakeCloudflare, TOKEN},
        *,
    };

    #[test]
    fn lists_databases_by_name() {
        let _server = FakeCloudflare::start("");
        let databases = list(ACCOUNT, &ApiToken::new(TOKEN)).unwrap();
        let names: Vec<_> = databases.iter().map(|database| &database.name).collect();
        assert_eq!(names, ["Blog", "shop"]);
        assert_eq!(databases[1].file_size, Some(20480.));
    }

    #[test]
    fn explains_problems_with_the_account() {
        let _server = FakeCloudflare::start("");
        let error = |account, token| {
            list(account, &ApiToken::new(token))
                .unwrap_err()
                .to_string()
        };
        assert_eq!(error(ACCOUNT, "wrong"), tr!("d1.unauthorized"));
        assert_eq!(error("../../user", TOKEN), tr!("d1.invalid_account"));
        testing::API.set("http://127.0.0.1:1".into());
        assert_eq!(error(ACCOUNT, TOKEN), tr!("d1.unreachable"));
    }

    #[test]
    fn converts_values_and_reports_errors() {
        let _server = FakeCloudflare::start("CREATE TABLE a(x)");
        let client = Client::new(FakeCloudflare::remote(), false);
        let answer = client
            .query("SELECT 1 AS a, 1.5 AS a, 'x', X'00FF', NULL", &[])
            .unwrap();
        assert_eq!(answer.columns[..2], ["a", "a"]);
        assert_eq!(
            answer.rows,
            [[
                Value::Integer(1),
                Value::Real(1.5),
                Value::Text("x".into()),
                Value::Blob(vec![0, 255]),
                Value::Null,
            ]]
        );
        assert_eq!(answer.rows_read, 1);
        let error = client.query("SELECT missing FROM a", &[]).unwrap_err();
        assert!(error.to_string().contains("no such column: missing"));
    }

    #[test]
    fn never_sends_a_statement_that_writes_when_locked() {
        let server = FakeCloudflare::start("CREATE TABLE a(x)");
        let client = Client::new(FakeCloudflare::remote(), false);
        for sql in ["DELETE FROM a", "SELECT 1; DROP TABLE a"] {
            let error = client.query(sql, &[]).unwrap_err();
            assert_eq!(error.to_string(), tr!("d1.locked"));
        }
        assert!(server.statements.lock().unwrap().is_empty());
    }

    #[test]
    fn a_cancelled_request_does_not_wait_for_the_answer() {
        // Accepts connections but never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        testing::API.set(format!("http://{}", listener.local_addr().unwrap()));
        let cancel = CancelToken::default();
        let mut client = Client::new(FakeCloudflare::remote(), true);
        client.set_cancel(cancel.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        let error = client.query("SELECT 1", &[]).unwrap_err();
        assert_eq!(error.to_string(), tr!("error.cancelled"));
        let error = client.query("DELETE FROM a", &[]).unwrap_err();
        assert!(error.is::<Uncertain>());
    }

    #[test]
    fn says_when_a_change_may_have_been_made() {
        let server = FakeCloudflare::start("CREATE TABLE a(x UNIQUE)");
        let client = Client::new(FakeCloudflare::remote(), true);
        let run = |sql: &str| client.query(sql, &[]);
        assert_eq!(run("INSERT INTO a VALUES (1), (2)").unwrap().changes, 2);

        // Refused, so certainly not made.
        let error = run("INSERT INTO a VALUES (1)").unwrap_err();
        assert!(!error.is::<Uncertain>());
        // Made, but the answer is an internal error.
        let error = run("INSERT INTO a VALUES (3) -- lose the answer").unwrap_err();
        assert!(error.is::<Uncertain>());
        assert_eq!(server.text("SELECT count(*) || '' FROM a"), "3");
        // A lost answer to a query that reads is an ordinary error.
        let error = run("SELECT 1 -- lose the answer").unwrap_err();
        assert!(!error.is::<Uncertain>());
        // Nothing was sent.
        testing::API.set("http://127.0.0.1:1".into());
        let error = run("DELETE FROM a").unwrap_err();
        assert!(!error.is::<Uncertain>());
    }

    #[test]
    fn tokens_stay_out_of_debug_output() {
        let text = format!("{:?}", FakeCloudflare::remote());
        assert!(!text.contains(TOKEN));
    }
}

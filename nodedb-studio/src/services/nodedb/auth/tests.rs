//! The auth client against a local HTTP server that answers from a script.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};

use nodedb_client::native::pool::PoolConfig;
use nodedb_types::protocol::AuthMethod as WireAuth;

use crate::models::admin::password::Secret;
use crate::models::auth::{ImpersonateRequest, RlsPreviewRequest};
use crate::models::connections::{AuthMethod, ConnectionDraft, ConnectionTarget, TlsConfig};
use crate::services::auth_data::AuthData;
use crate::services::connection_service::ConnectionService;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::auth::tokens::AUTH_SESSION_KIND;
use crate::services::nodedb::saved::{Fake, Vault};
use crate::services::nodedb::service::Session;
use crate::state::connections_registry::Credentials;

const GRANT: &str = r#"{"access_token":"grant-a","token_type":"Bearer","expires_in":60,"expires_in_secs":60,"session_id":"sid-1","impersonated_by":"operator"}"#;

/// What a path answers: a status and a body, or nothing at all.
type Script = fn(&str) -> Option<(u16, &'static str)>;

struct Server {
    url: String,
    /// `METHOD path token` of each request.
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }
}

fn read_head(stream: &mut TcpStream) -> String {
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let length = head.lines().find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())?
    });
    let mut body = vec![0u8; length.unwrap_or(0)];
    let _ = stream.read_exact(&mut body);
    head
}

/// `hold` keeps the first answer back until its sender sends or drops.
fn serve(script: Script, hold: Option<mpsc::Receiver<()>>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        let mut hold = hold;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let head = read_head(&mut stream);
            let mut first = head.lines().next().unwrap_or("").split(' ');
            let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
            let token = head
                .lines()
                .find_map(|l| l.split_once("Bearer "))
                .map_or("", |(_, t)| t);
            if let Ok(mut log) = log.lock() {
                log.push(format!("{method} {path} {token}"));
            }
            if let Some(wait) = hold.take() {
                let _ = wait.recv();
            }
            // `None` closes the connection with no answer.
            if let Some((status, body)) = script(path) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
    });
    Server { url, seen }
}

fn session(auth_url: &str) -> Session {
    // Nothing listens on port 1: a statement fails at once.
    let config = PoolConfig::new(
        "127.0.0.1:1",
        WireAuth::Password {
            username: "u".into(),
            password: "p".into(),
        },
    );
    let mut session = Session::new(config, "default".into(), "0.7.0".into(), "u");
    session.auth_url = Some(auth_url.to_string());
    session.auth_operator_token = Some(Secret::new("operator"));
    session.auth_session_token = Some(Secret::new("session"));
    session
}

fn on(server: &Server) -> NodeDbConnectionService {
    let mut svc = NodeDbConnectionService::default();
    // A proxy of the machine that runs the tests must not see them.
    svc.auth_http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("a client");
    *svc.session.borrow_mut() = Some(session(&server.url));
    svc
}

fn request() -> ImpersonateRequest {
    ImpersonateRequest {
        user_id: "usr_1".into(),
        reason: "test".into(),
        ttl_secs: Some(60),
    }
}

fn grants(path: &str) -> Option<(u16, &'static str)> {
    Some(if path.ends_with("/impersonate") {
        (200, GRANT)
    } else {
        (204, "")
    })
}

#[tokio::test]
async fn stop_sends_the_grant_only_to_the_server_that_issued_it() {
    let (a, b) = (serve(grants, None), serve(grants, None));
    let svc = on(&a);
    svc.impersonate_user(&request()).await.expect("a grant");
    *svc.session.borrow_mut() = Some(session(&b.url));

    svc.stop_impersonating().await.expect("ends");

    assert_eq!(
        a.seen(),
        [
            "POST /v1/operator/users/usr_1/impersonate operator",
            "POST /v1/me/stop-impersonating grant-a",
        ]
    );
    assert!(b.seen().is_empty(), "{:?}", b.seen());
    assert!(svc.active_impersonation().await.expect("reads").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_lands_after_a_switch_is_ended_on_its_own_server() {
    let (release, wait) = mpsc::channel();
    let (a, b) = (serve(grants, Some(wait)), serve(grants, None));
    let svc = on(&a);
    let req = request();
    let switch = async {
        for _ in 0..1000 {
            if !a.seen().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        *svc.session.borrow_mut() = Some(session(&b.url));
        release.send(()).expect("the server waits");
    };
    let (answer, ()) = tokio::join!(svc.impersonate_user(&req), switch);

    let e = answer.expect_err("nobody on B asked for it").to_string();
    assert!(e.contains("connection changed"), "{e}");
    assert!(e.contains("Studio ended the new"), "{e}");
    assert_eq!(a.seen().len(), 2, "{:?}", a.seen());
    assert!(b.seen().is_empty(), "{:?}", b.seen());
    assert!(svc.active_impersonation().await.expect("reads").is_none());
}

#[tokio::test]
async fn a_second_impersonation_does_not_lose_the_first() {
    let a = serve(grants, None);
    let svc = on(&a);
    svc.impersonate_user(&request()).await.expect("a grant");
    let e = svc.impersonate_user(&request()).await.expect_err("refused");
    assert!(e.to_string().contains("Stop that session first"), "{e}");
    assert_eq!(a.seen().len(), 1);
}

#[tokio::test]
async fn a_session_that_does_not_end_stays_listed_and_an_expired_one_does_not() {
    fn broken(path: &str) -> Option<(u16, &'static str)> {
        grants(path).map(|(s, b)| if s == 204 { (503, "") } else { (s, b) })
    }
    fn expired(path: &str) -> Option<(u16, &'static str)> {
        grants(path).map(|(s, b)| if s == 204 { (401, "") } else { (s, b) })
    }
    for (script, listed) in [(broken as Script, true), (expired, false)] {
        let a = serve(script, None);
        let svc = on(&a);
        svc.impersonate_user(&request()).await.expect("a grant");
        assert_eq!(svc.stop_impersonating().await.is_err(), listed);
        let active = svc.active_impersonation().await.expect("reads");
        assert_eq!(active.is_some(), listed);
    }
}

#[tokio::test]
async fn a_session_past_its_limit_blocks_nothing_when_its_server_is_gone() {
    fn broken(path: &str) -> Option<(u16, &'static str)> {
        path.ends_with("/impersonate").then_some((200, GRANT))
    }
    let a = serve(broken, None);
    let svc = on(&a);
    svc.impersonate_user(&request()).await.expect("a grant");
    svc.stop_impersonating().await.expect_err("no answer");
    if let Some(listed) = svc.impersonation.borrow_mut().as_mut() {
        listed.ends_at = 0;
    }
    assert!(svc.active_impersonation().await.expect("reads").is_none());
    svc.impersonate_user(&request()).await.expect("a new grant");
}

#[tokio::test]
async fn an_accepted_write_with_a_broken_answer_says_it_ran() {
    let a = serve(|_| Some((200, "{\"tok")), None);
    let e = on(&a).unban_user("usr_1").await.expect_err("cut off");
    assert!(e.to_string().contains("accepted the change"), "{e}");
}

/// The session moves to B while A answers the user lookup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_preview_opens_the_database_of_the_server_that_issued_its_grant() {
    fn script(path: &str) -> Option<(u16, &'static str)> {
        Some(match path {
            "/v1/org/members" => (200, r#"{"members":[]}"#),
            "/v1/org/roles" => (200, r#"{"roles":[]}"#),
            p if p.ends_with("/impersonate") => (200, GRANT),
            p if p.ends_with("/stop-impersonating") => (204, ""),
            _ => (200, r#"{"users":[]}"#),
        })
    }
    let (release, wait) = mpsc::channel();
    let a = serve(script, Some(wait));
    let svc = on(&a);
    let database_b = TcpListener::bind("127.0.0.1:0").expect("a port");
    database_b.set_nonblocking(true).expect("no wait");
    let mut to_b = session("http://127.0.0.1:1");
    to_b.config.addr = database_b.local_addr().expect("an address").to_string();
    let req = preview(true);
    let switch = async {
        for _ in 0..1000 {
            if !a.seen().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        *svc.session.borrow_mut() = Some(to_b);
        release.send(()).expect("the server waits");
    };
    let (answer, ()) = tokio::join!(svc.preview_rls(&req), switch);
    answer.expect_err("database A is closed");
    assert!(
        database_b.accept().is_err(),
        "the token of A reached database B"
    );
}

#[tokio::test]
async fn a_write_whose_answer_is_lost_is_unknown_and_not_failed() {
    let a = serve(|_| None, None);
    let svc = on(&a);
    let e = svc.unban_user("usr_1").await.expect_err("no answer");
    assert!(e.to_string().contains("can have run"), "{e}");
    assert!(!e.is_retriable());

    // Nothing listens there: the write never left.
    *svc.session.borrow_mut() = Some(session("http://127.0.0.1:1"));
    let e = svc.unban_user("usr_1").await.expect_err("no server");
    assert!(!e.to_string().contains("can have run"), "{e}");
}

#[test]
fn every_call_has_a_time_limit() {
    let api = crate::services::nodedb::auth::AuthApiClient::new(
        reqwest::Client::default(),
        "http://localhost".into(),
        None,
        None,
        None,
    );
    let built = api
        .request(reqwest::Method::GET, "http://localhost")
        .build()
        .expect("a request");
    assert!(built.timeout().is_some());
}

fn preview(execute_live: bool) -> RlsPreviewRequest {
    RlsPreviewRequest {
        user_id: "usr_1".into(),
        org_id: None,
        collection: "orders".into(),
        execute_live,
        audit_reason: None,
    }
}

#[tokio::test]
async fn a_preview_says_which_claims_it_could_not_read() {
    fn no_members(path: &str) -> Option<(u16, &'static str)> {
        Some(match path {
            "/v1/org/members" => (403, r#"{"code":"forbidden","detail":"no"}"#),
            "/v1/org/roles" => (200, r#"{"roles":[]}"#),
            _ => (200, r#"{"users":[]}"#),
        })
    }
    let a = serve(no_members, None);
    let got = on(&a).preview_rls(&preview(false)).await.expect("claims");
    assert_eq!(got.warnings.len(), 1, "{:?}", got.warnings);
    assert!(got.warnings[0].starts_with("Roles and permissions are unknown"));
}

#[tokio::test]
async fn a_preview_never_hides_a_session_it_could_not_close() {
    fn no_stop(path: &str) -> Option<(u16, &'static str)> {
        Some(match path {
            "/v1/org/members" => (200, r#"{"members":[]}"#),
            "/v1/org/roles" => (200, r#"{"roles":[]}"#),
            "/v1/me/stop-impersonating" => (503, ""),
            p if p.ends_with("/impersonate") => (200, GRANT),
            _ => (200, r#"{"users":[]}"#),
        })
    }
    let a = serve(no_stop, None);
    let svc = on(&a);
    let e = svc
        .preview_rls(&preview(true))
        .await
        .expect_err("no database");
    assert!(e.to_string().contains("sid-1 is still open"), "{e}");
    let active = svc.active_impersonation().await.expect("reads");
    assert_eq!(active.expect("listed").session_id, "sid-1");
}

fn draft(name: &str, auth_url: &str, keychain: bool) -> ConnectionDraft {
    ConnectionDraft {
        name: name.into(),
        target: ConnectionTarget::Origin {
            host: "db.test".into(),
            port: 6433,
        },
        database: String::new(),
        auth: AuthMethod::UserPassword,
        username: "alice".into(),
        keychain,
        tls: TlsConfig::default(),
        auth_url: Some(auth_url.into()),
        auth_metrics_url: None,
    }
}

fn values(fake: &Fake) -> Vec<String> {
    let items = fake.items.lock().expect("lock");
    let mut all: Vec<_> = items.values().cloned().collect();
    all.sort();
    all
}

fn typed(session_token: &str) -> Credentials {
    Credentials {
        auth_session_token: Some(Secret::new(session_token)),
        ..Credentials::default()
    }
}

#[tokio::test]
async fn each_connection_keeps_its_own_token_through_every_edit() {
    let dir = std::env::temp_dir().join(format!("nodedb-studio-tokens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let fake = Arc::new(Fake::default());
    let svc = NodeDbConnectionService::persistent_in(dir.clone(), Vault::Fake(fake.clone()));
    let save = async |d, creds, replacing: Option<&str>| {
        svc.save(d, creds, replacing.map(String::from))
            .await
            .expect("saves")
    };
    let none = Credentials::default;
    let token = async |entry: &_| {
        svc.auth_secret_for(entry, AUTH_SESSION_KIND, None)
            .await
            .expect("reads")
            .map(|t| t.expose().to_string())
    };
    let (one, two) = ("https://one.test", "https://two.test");

    // One auth server, two connections, two tokens.
    save(draft("b", one, true), typed("durable-b"), None).await;
    let a = save(draft("a", one, false), typed("run-only-a"), None).await;
    assert_eq!(values(&fake), ["durable-b"], "a is not in the keychain");

    // A copy has the token of its source, in an item of its own.
    let copy = svc.duplicate_connection("b").await.expect("copies");
    assert_eq!(token(&copy).await.as_deref(), Some("durable-b"));
    let mut off = draft(&copy.name, one, false);
    off.name = "copy".into();
    save(off, none(), Some(&copy.name)).await;
    assert_eq!(values(&fake), ["durable-b"], "b keeps its item");

    // A rename types no token and moves none.
    let b = save(draft("b2", one, true), none(), Some("b")).await;
    assert_eq!(values(&fake), ["durable-b"]);
    assert_eq!(token(&b).await.as_deref(), Some("durable-b"));
    assert_eq!(token(&a).await.as_deref(), Some("run-only-a"));

    // Checking the box files what this run remembers.
    save(draft("a", one, true), none(), Some("a")).await;
    assert_eq!(values(&fake), ["durable-b", "run-only-a"]);

    // Another URL, then no keychain: the old item goes, b's stays.
    save(draft("a", two, true), typed("two-a"), Some("a")).await;
    assert_eq!(values(&fake), ["durable-b", "two-a"]);
    save(draft("a", two, false), none(), Some("a")).await;
    assert_eq!(values(&fake), ["durable-b"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_locked_keychain_saves_neither_the_token_nor_the_connection() {
    let dir = std::env::temp_dir().join(format!("nodedb-studio-locked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let fake = Arc::new(Fake::default());
    fake.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    let svc = NodeDbConnectionService::persistent_in(dir.clone(), Vault::Fake(fake));
    let e = svc
        .save(draft("a", "https://one.test", true), typed("t"), None)
        .await;
    assert!(matches!(e, Err(StudioError::Refused { .. })));
    assert!(svc.saved.borrow().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

use super::*;

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";

/// The test admin's password, made fresh for each test run rather than
/// written into the source, so nothing here looks like a real credential.
fn password() -> &'static str {
    static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PASSWORD.get_or_init(token_urlsafe)
}

fn provider(store: Arc<Store>, grace: u64) -> OAuth {
    let mut config = OAuthConfig::new("https://mcp.example.com", "admin", password());
    config.refresh_grace_seconds = grace;
    OAuth::new(config, store).unwrap()
}

fn params(pairs: &[(&str, &str)]) -> Params {
    Params(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    )
}

/// Each test registers from its own address so the flood limit never
/// trips across a test's own calls.
const IP: &str = "203.0.113.7";

fn register(oauth: &OAuth, body: &str) -> Value {
    oauth.register(IP, body.as_bytes()).unwrap()
}

fn confidential(oauth: &OAuth) -> Value {
    register(
        oauth,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "client_name": "test"}"#,
    )
}

fn id(client: &Value) -> &str {
    client["client_id"].as_str().unwrap()
}

/// Authorise and sign in: the authorisation code.
fn sign_in(oauth: &OAuth, client: &Value) -> String {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let Authorize::Redirect(login) = oauth
        .authorize(
            IP,
            &params(&[
                ("client_id", id(client)),
                ("response_type", "code"),
                ("code_challenge", &challenge),
                ("redirect_uri", CALLBACK),
                ("state", "st"),
                ("scope", "omnimem"),
            ]),
        )
        .unwrap()
    else {
        panic!("expected the login page");
    };
    let session = login.split("session=").nth(1).unwrap();
    let prompt = oauth
        .sign_in_pending("", session)
        .expect("a pending sign-in");
    assert_eq!(prompt.redirect_host, "claude.ai");
    let back = oauth.complete_sign_in(session).unwrap().unwrap();
    assert!(back.starts_with(&format!("{CALLBACK}?code=")), "{back}");
    assert!(back.ends_with("&state=st"), "{back}");
    back.split("code=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .unwrap()
        .to_owned()
}

fn exchange(oauth: &OAuth, client: &Value, code: &str, verifier: &str) -> Result<Value, Failure> {
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", id(client)),
        ("redirect_uri", CALLBACK),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = client["client_secret"].as_str() {
        pairs.push(("client_secret", secret));
    }
    oauth.token("", &params(&pairs), None)
}

fn refresh(oauth: &OAuth, client: &Value, token: &str) -> Result<Value, Failure> {
    oauth.token(
        "",
        &params(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
            ("client_id", id(client)),
            (
                "client_secret",
                client["client_secret"].as_str().unwrap_or(""),
            ),
        ]),
        None,
    )
}

fn issue(oauth: &OAuth) -> (Value, Value) {
    let client = confidential(oauth);
    let code = sign_in(oauth, &client);
    let tokens = exchange(oauth, &client, &code, VERIFIER).unwrap();
    (client, tokens)
}

fn error_of(result: Result<Value, Failure>) -> (StatusCode, &'static str, String) {
    match result {
        Err(Failure::OAuth {
            status,
            error,
            description,
        }) => (status, error, description),
        // Neither arm prints what came back: a success carries tokens.
        Ok(_) => panic!("expected an OAuth error, got a success"),
        Err(Failure::Store(_)) => panic!("expected an OAuth error, got a store error"),
    }
}

#[test]
fn a_sign_in_issues_tokens_that_open_mcp() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (_, tokens) = issue(&oauth);
    assert_eq!(tokens["token_type"], "Bearer");
    assert_eq!(tokens["expires_in"], 3600);
    assert_eq!(tokens["scope"], "omnimem");
    assert!(
        oauth
            .verify_access(tokens["access_token"].as_str().unwrap())
            .unwrap()
    );
    assert!(
        !oauth
            .verify_access(tokens["refresh_token"].as_str().unwrap())
            .unwrap()
    );
    assert!(!oauth.verify_access("bogus").unwrap());
    assert!(!oauth.verify_access("").unwrap());
}

#[test]
fn a_live_access_token_names_the_client_it_was_issued_to() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let id = client["client_id"].as_str().unwrap();
    assert_eq!(
        oauth
            .access_client("", tokens["access_token"].as_str().unwrap())
            .unwrap()
            .as_deref(),
        Some(id)
    );
    // A refresh token isn't an access token, and a made-up one is nobody's.
    assert_eq!(
        oauth
            .access_client("", tokens["refresh_token"].as_str().unwrap())
            .unwrap(),
        None
    );
    assert_eq!(oauth.access_client("", "bogus").unwrap(), None);
}

#[test]
fn a_resource_stays_bound_through_exchange_rotation_replay_and_access() {
    let oauth = OAuth::new(
        OAuthConfig::new(
            "https://one.example/base,https://two.example",
            "admin",
            password(),
        ),
        Arc::new(Store::open_in_memory().unwrap()),
    )
    .unwrap();
    let client = register(
        &oauth,
        r#"{"redirect_uris":["https://claude.ai/api/mcp/auth_callback"],"token_endpoint_auth_method":"none"}"#,
    );
    let canonical = "https://one.example/base/mcp";
    let other = "https://two.example/mcp";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let mut authorize = params(&[
        ("client_id", id(&client)),
        ("response_type", "code"),
        ("code_challenge", &challenge),
        ("resource", other),
        ("resource", canonical),
    ]);
    let redirect = |form: &Params| match oauth.authorize_at(IP, "one.example", form).unwrap() {
        Authorize::Redirect(url) => url,
        Authorize::BadRequest(_) => panic!("expected a redirect for a registered client"),
    };
    assert!(redirect(&authorize).contains("error=invalid_target"));
    authorize.0.retain(|(_, value)| value != other);
    let login = redirect(&authorize);
    let (_, session) = login.split_once("session=").unwrap();
    assert!(oauth.sign_in_pending("two.example", session).is_none());
    assert!(oauth.sign_in_pending("one.example", session).is_some());
    let callback = oauth.complete_sign_in(session).unwrap().unwrap();
    let (_, code) = callback.split_once("code=").unwrap();

    let mut form = params(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", id(&client)),
        ("code_verifier", VERIFIER),
    ]);
    let token = |host, form: &Params| oauth.token(host, form, None);
    assert_eq!(error_of(token("two.example", &form)).1, "invalid_grant");
    form.0.push(("resource".into(), other.into()));
    assert_eq!(error_of(token("one.example", &form)).1, "invalid_target");
    form.0.last_mut().unwrap().1 = "https://ONE.example:443/base/mcp/".into();
    let pair = token("one.example", &form).unwrap();
    let original = pair["refresh_token"].as_str().unwrap();
    let mut refresh = params(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", original),
        ("client_id", id(&client)),
    ]);
    let rotated = token("one.example", &refresh).unwrap();
    assert_eq!(error_of(token("two.example", &refresh)).1, "invalid_grant");
    refresh.0.push(("resource".into(), canonical.into()));
    assert_eq!(token("one.example", &refresh).unwrap(), rotated);
    refresh.0.push(("resource".into(), other.into()));
    assert_eq!(error_of(token("one.example", &refresh)).1, "invalid_target");
    for pair in [&pair, &rotated] {
        let access = pair["access_token"].as_str().unwrap();
        assert_eq!(
            oauth
                .access_client("one.example", access)
                .unwrap()
                .as_deref(),
            Some(id(&client))
        );
        assert_eq!(oauth.access_client("two.example", access).unwrap(), None);
    }
}

#[test]
fn older_records_need_evidence_of_their_resource() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let client = confidential(&oauth);
    let expiry = now() + 60.0;
    let code = sign_in(&oauth, &client);
    let mut grant = store.with_oauth(|o| o.code(&code)).unwrap().unwrap();
    for old in [Value::Null, json!("https://other.example/mcp")] {
        grant["resource"] = old;
        store
            .with_oauth(|o| o.save_code(&code, &grant, expiry))
            .unwrap();
        assert_eq!(
            error_of(exchange(&oauth, &client, &code, VERIFIER)).1,
            "invalid_grant"
        );
    }
    grant["resource"] = json!("https://MCP.example.com:443/mcp");
    store
        .with_oauth(|o| o.save_code(&code, &grant, expiry))
        .unwrap();
    exchange(&oauth, &client, &code, VERIFIER).unwrap();

    let unbound = json!({"client_id": id(&client)});
    let rotated = json!({
        "client_id": id(&client),
        "rotated_to": {"access_token": "access", "refresh_token": "refresh"}
    });
    store
        .with_oauth(|o| {
            o.save_token(TokenKind::Access, "access", &unbound, expiry)?;
            o.save_token(TokenKind::Refresh, "refresh", &unbound, expiry)?;
            o.save_token(TokenKind::Refresh, "old", &rotated, expiry)
        })
        .unwrap();
    assert!(!oauth.verify_access("access").unwrap());
    for token in ["refresh", "old"] {
        assert_eq!(error_of(refresh(&oauth, &client, token)).1, "invalid_grant");
    }
}

#[test]
fn a_code_works_once_and_needs_the_verifier() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let code = sign_in(&oauth, &client);
    let wrong = "w".repeat(43);
    let (status, error, description) = error_of(exchange(&oauth, &client, &code, &wrong));
    assert_eq!((status, error), (StatusCode::UNAUTHORIZED, "invalid_grant"));
    assert_eq!(description, "incorrect code_verifier");
    exchange(&oauth, &client, &code, VERIFIER).unwrap();
    let (_, error, description) = error_of(exchange(&oauth, &client, &code, VERIFIER));
    assert_eq!(error, "invalid_grant");
    assert_eq!(description, "authorization code does not exist");
}

#[test]
fn another_client_cannot_use_a_code_or_a_refresh_token() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let other = confidential(&oauth);
    let code = sign_in(&oauth, &client);
    let (_, _, description) = error_of(exchange(&oauth, &other, &code, VERIFIER));
    assert_eq!(description, "authorization code does not exist");
    let (_, _, description) = error_of(refresh(
        &oauth,
        &other,
        tokens["refresh_token"].as_str().unwrap(),
    ));
    assert_eq!(description, "refresh token does not exist");
}

#[test]
fn a_rotated_refresh_token_replays_its_successor_within_the_grace_window() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let original = tokens["refresh_token"].as_str().unwrap();
    let first = refresh(&oauth, &client, original).unwrap();
    assert_ne!(first["access_token"], tokens["access_token"]);
    assert_ne!(first["refresh_token"], tokens["refresh_token"]);
    assert_eq!(refresh(&oauth, &client, original).unwrap(), first);
    let second = refresh(&oauth, &client, first["refresh_token"].as_str().unwrap()).unwrap();
    assert_ne!(second["refresh_token"], first["refresh_token"]);
    assert_ne!(second["access_token"], first["access_token"]);
}

#[test]
fn a_rotated_refresh_token_dies_when_its_grace_window_ends() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let (client, tokens) = issue(&oauth);
    let original = tokens["refresh_token"].as_str().unwrap();
    refresh(&oauth, &client, original).unwrap();
    store
        .with_oauth(|o| {
            let record = o.token(TokenKind::Refresh, original)?.unwrap();
            o.save_token(TokenKind::Refresh, original, &record, now() - 1.0)
        })
        .unwrap();
    let (_, _, description) = error_of(refresh(&oauth, &client, original));
    assert_eq!(description, "refresh token does not exist");
}

#[test]
fn without_a_grace_window_the_old_token_goes_at_once() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 0);
    let (client, tokens) = issue(&oauth);
    let original = tokens["refresh_token"].as_str().unwrap();
    refresh(&oauth, &client, original).unwrap();
    let (_, error, _) = error_of(refresh(&oauth, &client, original));
    assert_eq!(error, "invalid_grant");
}

// The cap is copied from record to record, never recomputed, so the two
// reads must be the same f64.
#[allow(clippy::float_cmp)]
#[test]
fn a_refresh_chain_keeps_its_absolute_cap() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let (client, tokens) = issue(&oauth);
    let cap = |token: &str| {
        store
            .with_oauth(|o| o.token(TokenKind::Refresh, token))
            .unwrap()
            .unwrap()["absolute_expires_at"]
            .as_f64()
            .unwrap()
    };
    let original = cap(tokens["refresh_token"].as_str().unwrap());
    let next = refresh(&oauth, &client, tokens["refresh_token"].as_str().unwrap()).unwrap();
    assert_eq!(cap(next["refresh_token"].as_str().unwrap()), original);
}

#[test]
fn a_narrower_scope_than_granted_is_all_a_refresh_may_ask_for() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let result = oauth.token(
        "",
        &params(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", tokens["refresh_token"].as_str().unwrap()),
            ("client_id", id(&client)),
            ("client_secret", client["client_secret"].as_str().unwrap()),
            ("scope", "admin"),
        ]),
        None,
    );
    let (status, error, _) = error_of(result);
    assert_eq!((status, error), (StatusCode::BAD_REQUEST, "invalid_scope"));
}

#[test]
fn tokens_survive_a_restart() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let (client, tokens) = issue(&provider(store.clone(), 120));
    let restarted = provider(store, 120);
    assert!(
        restarted
            .verify_access(tokens["access_token"].as_str().unwrap())
            .unwrap()
    );
    refresh(
        &restarted,
        &client,
        tokens["refresh_token"].as_str().unwrap(),
    )
    .unwrap();
}

#[test]
fn revoking_an_access_token_closes_mcp_to_it() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let access = tokens["access_token"].as_str().unwrap();
    oauth
        .revoke(
            &params(&[
                ("token", access),
                ("client_id", id(&client)),
                ("client_secret", client["client_secret"].as_str().unwrap()),
            ]),
            None,
        )
        .unwrap();
    assert!(!oauth.verify_access(access).unwrap());
}

#[test]
fn public_clients_get_no_secret_and_use_pkce_alone() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "token_endpoint_auth_method": "none"}"#,
    );
    assert!(client.get("client_secret").is_none());
    assert!(client.get("client_secret_expires_at").is_none());
    let code = sign_in(&oauth, &client);
    exchange(&oauth, &client, &code, VERIFIER).unwrap();
}

#[test]
fn basic_authentication_is_checked_against_the_form() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "token_endpoint_auth_method": "client_secret_basic"}"#,
    );
    let code = sign_in(&oauth, &client);
    let form = params(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("client_id", id(&client)),
        ("redirect_uri", CALLBACK),
        ("code_verifier", VERIFIER),
    ]);
    let secret = client["client_secret"].as_str().unwrap();
    let header = |user: &str| format!("Basic {}", STANDARD.encode(format!("{user}:{secret}")));
    let (_, error, description) = error_of(oauth.token("", &form, Some(&header("someone-else"))));
    assert_eq!(error, "invalid_client");
    assert_eq!(description, "Client ID mismatch in Basic auth");
    let (_, _, description) = error_of(oauth.token("", &form, None));
    assert_eq!(
        description,
        "Missing or invalid Basic authentication in Authorization header"
    );
    oauth.token("", &form, Some(&header(id(&client)))).unwrap();
}

#[test]
fn secrets_are_stored_only_as_hashes() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let client = confidential(&oauth);
    let stored = store
        .with_oauth(|o| o.client(id(&client)))
        .unwrap()
        .unwrap();
    let secret = client["client_secret"].as_str().unwrap();
    assert_eq!(secret.len(), 64);
    assert!(stored.get("client_secret").is_none());
    assert_eq!(stored["client_secret_sha256"], secret_hash(secret));
}

#[test]
fn sign_ins_expire_and_are_capped() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let sign_in = |created_at: f64| Pending {
        client_id: "c".into(),
        client_name: None,
        state: None,
        scopes: None,
        code_challenge: "x".into(),
        redirect_uri: CALLBACK.into(),
        redirect_uri_provided_explicitly: true,
        resource: "https://mcp.example.com/mcp".into(),
        created_at,
    };
    let stale = oauth.begin_sign_in(sign_in(now() - AUTH_CODE_SECONDS - 1.0));
    assert!(oauth.sign_in_pending("", &stale).is_none());
    for _ in 0..PENDING_LIMIT + 5 {
        oauth.begin_sign_in(sign_in(now()));
    }
    assert_eq!(oauth.pending().len(), PENDING_LIMIT);
}

#[test]
fn the_login_page_names_the_client_and_where_it_sends_you() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let Authorize::Redirect(login) = oauth
        .authorize(
            IP,
            &params(&[
                ("client_id", id(&client)),
                ("response_type", "code"),
                ("code_challenge", &challenge),
            ]),
        )
        .unwrap()
    else {
        panic!("expected the login page");
    };
    let session = login.split("session=").nth(1).unwrap();
    assert_eq!(
        oauth.sign_in_pending("", session),
        Some(SignInPrompt {
            client: "test".into(),
            redirect_host: "claude.ai".into(),
        })
    );
}

#[test]
fn registrations_are_capped_field_by_field() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let long = "x".repeat(MAX_TEXT_FIELD + 1);
    let refused = |body: String| match oauth.register(IP, body.as_bytes()) {
        Err(Failure::OAuth {
            error: "invalid_client_metadata",
            description,
            ..
        }) => description,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert!(
        refused(format!(
            r#"{{"redirect_uris": ["https://a.example/cb"], "client_name": "{long}"}}"#
        ))
        .contains("client_name: String should have at most")
    );
    let many: Vec<String> = (0..=MAX_LIST_ITEMS)
        .map(|i| format!("https://a{i}.example/cb"))
        .collect();
    assert!(
        refused(format!(
            r#"{{"redirect_uris": {}}}"#,
            serde_json::to_string(&many).unwrap()
        ))
        .contains("redirect_uris: List should have at most")
    );
    let jwks = format!(r#"{{"keys": ["{}"]}}"#, "k".repeat(MAX_JWKS_BYTES));
    assert!(
        refused(format!(
            r#"{{"redirect_uris": ["https://a.example/cb"], "jwks": {jwks}}}"#
        ))
        .contains("jwks: Input should be at most")
    );
    for bad in [
        "javascript:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "https://a.example/cb#fragment",
    ] {
        assert!(
            refused(format!(r#"{{"redirect_uris": ["{bad}"]}}"#)).contains("redirect_uris.0"),
            "{bad} should be refused"
        );
    }
    // An app's own scheme, and loopback http, are how native clients work.
    register(
        &oauth,
        r#"{"redirect_uris": ["myapp://callback", "http://127.0.0.1:3000/cb"]}"#,
    );
}

#[test]
fn pkce_parameters_must_be_well_formed() {
    assert!(pkce_well_formed(VERIFIER));
    assert!(pkce_well_formed(&"a".repeat(128)));
    assert!(!pkce_well_formed(&"a".repeat(42)));
    assert!(!pkce_well_formed(&"a".repeat(129)));
    assert!(!pkce_well_formed(""));
    assert!(!pkce_well_formed(&format!("{}+/=", "a".repeat(43))));

    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let Authorize::Redirect(location) = oauth
        .authorize(
            IP,
            &params(&[
                ("client_id", id(&client)),
                ("response_type", "code"),
                ("code_challenge", "short"),
                ("state", "st"),
            ]),
        )
        .unwrap()
    else {
        panic!("a bad challenge goes back to the client as an error");
    };
    assert!(location.contains("error=invalid_request"), "{location}");
    assert!(location.contains("code_challenge"), "{location}");

    let code = sign_in(&oauth, &client);
    let (status, error, description) = error_of(exchange(&oauth, &client, &code, "short"));
    assert_eq!(
        (status, error),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    assert!(description.starts_with("code_verifier"), "{description}");
}

#[test]
fn floods_of_registrations_and_sign_ins_are_throttled_per_address() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let body = r#"{"redirect_uris": ["https://a.example/cb"]}"#;
    let mut refused = None;
    for _ in 0..=UNAUTHENTICATED_ATTEMPTS {
        if let Err(Failure::OAuth { status, .. }) = oauth.register("198.51.100.1", body.as_bytes())
        {
            refused = Some(status);
            break;
        }
    }
    assert_eq!(refused, Some(StatusCode::TOO_MANY_REQUESTS));
    // Another address is unaffected.
    oauth.register("198.51.100.2", body.as_bytes()).unwrap();
}

#[test]
fn the_client_table_is_capped_with_idle_clients_purged_first() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let body = r#"{"redirect_uris": ["https://a.example/cb"]}"#;
    // Fill the table straight through the store, backdated so every
    // client counts as idle.
    store
        .with_oauth(|o| {
            for i in 0..CLIENT_LIMIT {
                o.save_client(&format!("c{i}"), &json!({"client_id": format!("c{i}")}))?;
            }
            Ok::<_, StoreError>(())
        })
        .unwrap();
    store
        .read_oauth(|o| {
            o.conn_for_tests().execute(
                "UPDATE oauth_clients SET created_at = created_at - ?1",
                [IDLE_CLIENT_SECONDS + 1.0],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let client = oauth.register(IP, body.as_bytes()).unwrap();
    assert!(client["client_id"].is_string());
    // The fn item can't stand in for the closure: `with_oauth` wants it
    // for any store lifetime and the method is tied to one.
    #[allow(clippy::redundant_closure_for_method_calls)]
    let count = store.with_oauth(|o| o.client_count()).unwrap();
    assert!(count <= CLIENT_LIMIT);
}

#[test]
fn the_login_limiter_stays_bounded_across_many_addresses() {
    let mut limiter = LoginLimiter::default();
    let at = 10_000.0;
    for i in 0..LIMITER_ENTRIES * 2 {
        limiter.record_failure(&format!("ip{i}"), (i as f64).mul_add(0.001, at), 900.0);
    }
    assert!(limiter.failures.len() <= LIMITER_ENTRIES + 1);
}

#[test]
fn credentials_need_both_parts() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let wrong = format!("{}x", password());
    assert!(oauth.verify_credentials("admin", password()));
    assert!(!oauth.verify_credentials("admin", &wrong));
    assert!(!oauth.verify_credentials("notadmin", password()));
}

#[test]
fn the_login_limiter_blocks_resets_and_rolls_off() {
    let mut limiter = LoginLimiter::default();
    let at = 10_000.0;
    assert!(!limiter.is_blocked("ip", at, 3, 900.0));
    for _ in 0..3 {
        limiter.record_failure("ip", at, 900.0);
    }
    assert!(limiter.is_blocked("ip", at, 3, 900.0));
    assert!(
        !limiter.is_blocked("ip", at + 1000.0, 3, 900.0),
        "rolled off"
    );
    for _ in 0..3 {
        limiter.record_failure("ip", at, 900.0);
    }
    limiter.reset("ip");
    assert!(!limiter.is_blocked("ip", at, 3, 900.0));
    for _ in 0..50 {
        limiter.record_failure("other", at, 900.0);
    }
    assert!(!limiter.is_blocked("other", at, 0, 900.0), "0 turns it off");
}

#[test]
fn settings_fall_back_and_clamp_as_6x_did() {
    assert_eq!(
        omnimem_core::env::clamp_whole_number("N", None, 30, 1, 90),
        30
    );
    assert_eq!(
        omnimem_core::env::clamp_whole_number("N", Some("not a number"), 30, 1, 90),
        30
    );
    assert_eq!(
        omnimem_core::env::clamp_whole_number("N", Some("0"), 30, 1, 90),
        1
    );
    assert_eq!(
        omnimem_core::env::clamp_whole_number("N", Some("100000"), 30, 1, 90),
        90
    );
    assert_eq!(
        omnimem_core::env::clamp_whole_number("N", Some("-5"), 120, 0, 3600),
        0
    );
}

#[test]
fn urls_are_derived_as_pydantic_serialised_them() {
    let urls = Urls::parse("https://mcp.example.com").unwrap();
    assert_eq!(urls.issuer, "https://mcp.example.com/");
    assert_eq!(urls.prefix, "https://mcp.example.com");
    assert_eq!(urls.resource, "https://mcp.example.com/mcp");
    assert_eq!(
        urls.resource_metadata_url,
        "https://mcp.example.com/.well-known/oauth-protected-resource/mcp"
    );
    let nested = Urls::parse("https://example.com/omnimem/").unwrap();
    assert_eq!(
        nested.resource_metadata_path,
        "/.well-known/oauth-protected-resource/omnimem/mcp"
    );
    assert!(Urls::parse("http://localhost:8765").is_ok());
    assert!(Urls::parse("http://mcp.example.com").is_err());
    assert!(Urls::parse("https://mcp.example.com/?a=1").is_err());
    assert!(Urls::parse("https://mcp.example.com/#x").is_err());
    assert!(Urls::parse("not a url").is_err());
}

#[test]
fn resource_comparison_keeps_the_origin_and_the_whole_path() {
    let target = "https://mcp.example.com/team/mcp";
    assert!(matches_resource(
        "https://MCP.example.com:443/team/mcp",
        target
    ));
    for other in [
        "http://mcp.example.com/team/mcp",
        "https://mcp.example.com:8443/team/mcp",
        "https://mcp.example.com/mcp",
        "https://mcp.example.com/team/mcp?tenant=2",
        "https://mcp.example.com/team/mcp#part",
        "https://other.example.com/team/mcp",
        "/team/mcp",
        "",
    ] {
        assert!(!matches_resource(other, target), "{other}");
    }
}

#[test]
fn a_listed_base_url_answers_each_host_with_its_own_address() {
    let set =
        UrlSet::parse("https://box.tail.ts.net, https://mcp.example.com:8443/omnimem").unwrap();
    assert_eq!(
        set.for_host("box.tail.ts.net").issuer,
        "https://box.tail.ts.net/"
    );
    assert_eq!(
        set.for_host("BOX.tail.ts.net:443").issuer,
        "https://box.tail.ts.net/"
    );
    assert_eq!(
        set.for_host("mcp.example.com:8443").resource,
        "https://mcp.example.com:8443/omnimem/mcp"
    );
    // A host it doesn't list gets the first entry, as one URL always did.
    assert_eq!(
        set.for_host("other.example").issuer,
        "https://box.tail.ts.net/"
    );
    assert_eq!(set.for_host("").issuer, "https://box.tail.ts.net/");
    assert_eq!(
        set.resource_metadata_paths(),
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource/omnimem/mcp"
        ]
    );
    assert!(
        UrlSet::parse("https://a.example, http://b.example")
            .unwrap_err()
            .contains("http://b.example")
    );
    assert!(UrlSet::parse(" , ").is_err());
}

#[test]
fn a_star_answers_with_the_address_the_request_used() {
    let set = UrlSet::parse("*").unwrap();
    assert_eq!(
        set.for_host("x.trycloudflare.com").resource,
        "https://x.trycloudflare.com/mcp"
    );
    assert_eq!(
        set.for_host("localhost:8765").issuer,
        "http://localhost:8765/"
    );
    assert_eq!(
        set.for_host("127.0.0.1:8765").issuer,
        "http://127.0.0.1:8765/"
    );
    assert_eq!(set.for_host("").issuer, "http://localhost/");
    // A listed entry still wins over `*` for its own host.
    let mixed = UrlSet::parse("https://mcp.example.com/omnimem,*").unwrap();
    assert_eq!(
        mixed.for_host("mcp.example.com").resource,
        "https://mcp.example.com/omnimem/mcp"
    );
    assert_eq!(
        mixed.for_host("box.tail.ts.net").issuer,
        "https://box.tail.ts.net/"
    );
}

#[test]
fn helpers_match_the_python_they_replace() {
    assert_eq!(percent_decode("a%20b+c%zz").as_deref(), Some("a b+c%zz"));
    assert_eq!(python_list(&["a".into(), "b".into()]), "['a', 'b']");
    assert_eq!(
        with_query("https://x.example/cb?keep=1&blank=", &[("error", "a b")]),
        "https://x.example/cb?keep=1&error=a+b"
    );
    let id = uuid4();
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert_eq!(token_urlsafe().len(), 43);
    // A Host header's form of a URL, and nothing for what isn't one.
    assert_eq!(
        authority("HTTPS://MCP.Example.com:443/x"),
        "mcp.example.com"
    );
    assert_eq!(
        authority("https://mcp.example.com:8443"),
        "mcp.example.com:8443"
    );
    assert_eq!(authority("not a url"), "");
}

#[test]
fn a_base_url_that_cannot_be_served_says_what_is_wrong_with_it() {
    let refused = |base: &str| {
        let config = OAuthConfig::new(base, "admin", password());
        match OAuth::new(config, Arc::new(Store::open_in_memory().unwrap())) {
            Err(problem) => problem,
            Ok(_) => panic!("{base} should have been refused"),
        }
    };
    assert_eq!(
        refused("http://mcp.example.com"),
        "OAUTH_BASE_URL=http://mcp.example.com must use https (plain http only for localhost)"
    );
    assert_eq!(
        refused("https://admin:pw@mcp.example.com"),
        "OAUTH_BASE_URL=https://admin:pw@mcp.example.com must not contain user credentials"
    );
    assert!(refused("https://mcp.example.com/#x").ends_with("must not have a fragment"));
    assert!(refused("https://mcp.example.com/?a=1").ends_with("must not have a query string"));
    assert!(refused("mcp.example.com").contains("is not a URL"));
    assert_eq!(refused(" , "), "OAUTH_BASE_URL= ,  is empty");
    // In a list, the entry at fault is named.
    assert_eq!(
        refused("https://a.example,ftp://b.example"),
        "OAUTH_BASE_URL=https://a.example,ftp://b.example has an entry ftp://b.example that \
             must use https (plain http only for localhost)"
    );
}

#[test]
fn a_registration_echoes_every_field_it_keeps_and_names_every_one_it_refuses() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{
                "redirect_uris": ["https://a.example/cb"],
                "client_name": "Tide Tables",
                "client_uri": "https://A.example",
                "logo_uri": "",
                "contacts": ["ops@a.example"],
                "tos_uri": "https://a.example/tos",
                "policy_uri": "https://a.example/privacy",
                "jwks_uri": "https://a.example/jwks.json",
                "jwks": {"keys": []},
                "software_id": "tide-tables",
                "software_version": "1.2",
                "application_type": "web",
                "response_types": ["code"],
                "grant_types": ["authorization_code", "refresh_token"],
                "scope": "openid omnimem",
                "token_endpoint_auth_method": "client_secret_basic"
            }"#,
    );
    // In the order the SDK's model serialised them, URLs normalised, the
    // empty logo left out, the scope the one there is.
    let names: Vec<&str> = client
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        names,
        [
            "response_types",
            "scope",
            "client_name",
            "client_uri",
            "contacts",
            "tos_uri",
            "policy_uri",
            "jwks_uri",
            "jwks",
            "software_id",
            "software_version",
            "redirect_uris",
            "token_endpoint_auth_method",
            "grant_types",
            "application_type",
            "client_id",
            "client_secret",
            "client_id_issued_at",
            "client_secret_expires_at",
        ]
    );
    assert_eq!(client["client_uri"], "https://a.example/");
    assert_eq!(client["contacts"], json!(["ops@a.example"]));
    assert_eq!(client["jwks"], json!({"keys": []}));
    assert_eq!(client["scope"], "omnimem");
    assert_eq!(client["application_type"], "web");
    assert_eq!(client["token_endpoint_auth_method"], "client_secret_basic");
    assert_eq!(client["client_secret_expires_at"], 0);

    let refused = |body: &str| match oauth.register(IP, body.as_bytes()) {
        Err(Failure::OAuth {
            status: StatusCode::BAD_REQUEST,
            error: "invalid_client_metadata",
            description,
        }) => description,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert_eq!(
        refused(
            r#"{
                    "redirect_uris": "https://a.example/cb",
                    "token_endpoint_auth_method": "telepathy",
                    "application_type": "desktop",
                    "response_types": "code",
                    "scope": 7,
                    "client_uri": "ftp://a.example",
                    "logo_uri": "not a url",
                    "contacts": ["ops@a.example", 5]
                }"#
        ),
        "redirect_uris: Input should be a valid list\n\
             token_endpoint_auth_method: Input should be 'none', 'client_secret_post', \
             'client_secret_basic' or 'private_key_jwt'\n\
             application_type: Input should be 'web' or 'native'\n\
             response_types: Input should be a valid list\n\
             scope: Input should be a valid string\n\
             client_uri: Input should be a valid URL\n\
             logo_uri: Input should be a valid URL\n\
             contacts.1: Input should be a valid string"
    );
    let long = "x".repeat(MAX_TEXT_FIELD + 1);
    let many: Vec<&str> = vec!["a"; MAX_LIST_ITEMS + 1];
    assert_eq!(
        refused(&format!(
            r#"{{"redirect_uris": [], "contacts": ["{long}"], "grant_types": {}}}"#,
            serde_json::to_string(&many).unwrap()
        )),
        format!(
            "redirect_uris: List should have at least 1 item after validation, not 0\n\
                 contacts.0: String should have at most {MAX_TEXT_FIELD} characters\n\
                 grant_types: List should have at most {MAX_LIST_ITEMS} items"
        )
    );
    assert_eq!(refused("[]"), ": Input should be an object");
    assert!(refused("{").starts_with(": Invalid JSON: "));
    let redirect = r#""redirect_uris": ["https://a.example/cb"]"#;
    assert_eq!(
        refused(&format!(
            r#"{{{redirect}, "grant_types": ["refresh_token"]}}"#
        )),
        "grant_types must include 'authorization_code'"
    );
    assert!(
        refused(&format!(
            r#"{{{redirect}, "grant_types": ["authorization_code", "{JWT_BEARER}"]}}"#
        ))
        .starts_with(&format!("grant_types must not include '{JWT_BEARER}'"))
    );
    assert_eq!(
        refused(&format!(r#"{{{redirect}, "response_types": ["token"]}}"#)),
        "response_types must include 'code' for authorization_code grant"
    );
}

/// What an authorisation request that can't go to the login page gets.
fn refused_authorisation(oauth: &OAuth, pairs: &[(&str, &str)]) -> Authorize {
    oauth.authorize(IP, &params(pairs)).unwrap()
}

#[test]
fn an_authorisation_request_is_checked_before_anyone_signs_in() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));

    // With no client to send it back to, the error is shown here.
    let Authorize::BadRequest(body) = refused_authorisation(&oauth, &[("state", "st")]) else {
        panic!("expected an error page");
    };
    assert_eq!(
        body,
        json!({
            "error": "invalid_request",
            "error_description": "client_id: Field required\nresponse_type: Field required\n\
                    code_challenge: Field required",
            "state": "st",
        })
    );

    // With a known client and its one redirect, it goes back there.
    let long_state = "s".repeat(1025);
    let Authorize::Redirect(back) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&client)),
            ("response_type", "code"),
            ("code_challenge", "too-short"),
            ("code_challenge_method", "plain"),
            ("state", &long_state),
        ],
    ) else {
        panic!("expected a redirect back to the client");
    };
    let back = Url::parse(&back).unwrap();
    assert!(back.as_str().starts_with(CALLBACK), "{back}");
    let sent: HashMap<String, String> = back.query_pairs().into_owned().collect();
    assert_eq!(sent["error"], "invalid_request");
    assert_eq!(
        sent["error_description"],
        "state: String should have at most 1024 characters\n\
             code_challenge: Input should be 43 to 128 characters of [A-Za-z0-9._~-]\n\
             code_challenge_method: Input should be 'S256'"
    );

    // A redirect that isn't a URL can't be sent anywhere at all.
    let Authorize::BadRequest(body) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&client)),
            ("response_type", "code"),
            ("code_challenge", &challenge),
            ("redirect_uri", "not a url"),
        ],
    ) else {
        panic!("expected an error page");
    };
    assert_eq!(
        body["error_description"],
        "redirect_uri: Input should be a valid URL"
    );

    // Another server's resource is refused, back at the client.
    let Authorize::Redirect(back) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&client)),
            ("response_type", "code"),
            ("code_challenge", &challenge),
            ("resource", "https://other.example/mcp"),
        ],
    ) else {
        panic!("expected a redirect back to the client");
    };
    assert!(back.contains("error=invalid_target"), "{back}");

    // A client with two redirects has to say which.
    let two = register(
        &oauth,
        r#"{"redirect_uris": ["https://a.example/cb", "https://b.example/cb"]}"#,
    );
    let Authorize::BadRequest(body) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&two)),
            ("response_type", "code"),
            ("code_challenge", &challenge),
        ],
    ) else {
        panic!("expected an error page");
    };
    assert_eq!(
        body["error_description"],
        "redirect_uri must be specified unless the client has exactly one registered URI"
    );
}

#[test]
fn a_scope_asked_for_twice_is_granted_once() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let Authorize::Redirect(login) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&client)),
            ("response_type", "code"),
            ("code_challenge", &challenge),
            ("redirect_uri", CALLBACK),
            ("scope", "omnimem openid omnimem"),
        ],
    ) else {
        panic!("expected the login page");
    };
    let session = login.split("session=").nth(1).unwrap();
    let back = oauth.complete_sign_in(session).unwrap().unwrap();
    let code = back.split("code=").nth(1).unwrap();
    let tokens = exchange(&oauth, &client, code, VERIFIER).unwrap();
    assert_eq!(tokens["scope"], "omnimem");
    // The sign-in is used up: a second submission of the form finds nothing.
    assert_eq!(oauth.complete_sign_in(session).unwrap(), None);
}

#[test]
fn the_login_page_falls_back_to_what_it_has_for_an_unnamed_app() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["myapp:callback"], "client_name": "  ", "token_endpoint_auth_method": "none"}"#,
    );
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let Authorize::Redirect(login) = refused_authorisation(
        &oauth,
        &[
            ("client_id", id(&client)),
            ("response_type", "code"),
            ("code_challenge", &challenge),
        ],
    ) else {
        panic!("expected the login page");
    };
    let session = login.split("session=").nth(1).unwrap();
    // No name worth showing and no host in the redirect: the client's ID
    // and the redirect as registered.
    assert_eq!(
        oauth.sign_in_pending("", session),
        Some(SignInPrompt {
            client: id(&client).to_owned(),
            redirect_host: "myapp:callback".into(),
        })
    );
    assert_eq!(oauth.sign_in_pending("", "no-such-session"), None);
}

#[test]
fn the_token_endpoint_names_each_field_it_is_missing() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = confidential(&oauth);
    let secret = client["client_secret"].as_str().unwrap();
    let ask = |pairs: &[(&str, &str)]| {
        let mut all = vec![("client_id", id(&client)), ("client_secret", secret)];
        all.extend_from_slice(pairs);
        error_of(oauth.token("", &params(&all), None))
    };
    assert_eq!(
        ask(&[]),
        (
            StatusCode::BAD_REQUEST,
            "invalid_request",
            ": Unable to extract tag using discriminator 'grant_type'".into()
        )
    );
    assert_eq!(
        ask(&[
            ("grant_type", "authorization_code"),
            ("redirect_uri", "not a url")
        ])
        .2,
        "authorization_code.code: Field required\n\
             authorization_code.redirect_uri: Input should be a valid URL\n\
             authorization_code.code_verifier: Field required"
    );
    assert_eq!(
        ask(&[("grant_type", "refresh_token")]).2,
        "refresh_token.refresh_token: Field required"
    );
    assert_eq!(
        ask(&[("grant_type", JWT_BEARER)]).2,
        format!("{JWT_BEARER}.assertion: Field required")
    );
    // No client is registered for the assertion grant, so it stops there.
    assert_eq!(
        ask(&[("grant_type", JWT_BEARER), ("assertion", "a.b.c")]),
        (
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "Unsupported grant type (supported grant types are ['authorization_code', \
                 'refresh_token'])"
                .into()
        )
    );
    assert_eq!(
        ask(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", "x"),
            ("resource", "https://other.example/mcp"),
        ]),
        (
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "The requested resource is not this MCP endpoint".into()
        )
    );
    assert_eq!(
        ask(&[("grant_type", "refresh_token"), ("refresh_token", "x")]),
        (
            StatusCode::UNAUTHORIZED,
            "invalid_grant",
            "refresh token does not exist".into()
        )
    );
    // The code leg: the redirect has to be the one the sign-in used, and
    // the verifier has to be a verifier.
    let code = sign_in(&oauth, &client);
    let with_code = |redirect: &str, verifier: &str| {
        ask(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
        ])
        .2
    };
    assert_eq!(
        with_code("https://claude.ai/elsewhere", VERIFIER),
        "redirect_uri did not match the one used when creating auth code"
    );
    assert_eq!(
        with_code(CALLBACK, "short"),
        "code_verifier: Input should be 43 to 128 characters of [A-Za-z0-9._~-]"
    );
}

#[test]
fn a_client_is_authenticated_the_way_it_registered() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    let client = confidential(&oauth);
    let refused = |pairs: &[(&str, &str)], authorization: Option<&str>| {
        let (status, error, description) = error_of(oauth.token("", &params(pairs), authorization));
        assert_eq!(
            (status, error),
            (StatusCode::UNAUTHORIZED, "invalid_client")
        );
        description
    };
    assert_eq!(refused(&[("client_id", "")], None), "Missing client_id");
    assert_eq!(refused(&[("client_id", "nope")], None), "Invalid client_id");
    assert_eq!(
        refused(&[("client_id", id(&client))], None),
        "Client secret is required"
    );
    assert_eq!(
        refused(&[("client_id", id(&client)), ("client_secret", "")], None),
        "Client secret is required"
    );

    let basic = register(
        &oauth,
        r#"{"redirect_uris": ["https://a.example/cb"], "token_endpoint_auth_method": "client_secret_basic"}"#,
    );
    for header in ["Basic !!!not-base64!!!", "Basic bm8tY29sb24"] {
        assert_eq!(
            refused(&[("client_id", id(&basic))], Some(header)),
            "Invalid Basic authentication header",
            "{header}"
        );
    }
    assert_eq!(
        refused(&[("client_id", id(&basic))], Some("Bearer abc")),
        "Missing or invalid Basic authentication in Authorization header"
    );

    // Records a registration here can't make, as an older or damaged
    // store might hold them.
    let hash = secret_hash("s3cret");
    store
        .with_oauth(|o| {
            o.save_client("no-method", &json!({"client_id": "no-method"}))?;
            o.save_client(
                "no-secret",
                &json!({"client_id": "no-secret", "token_endpoint_auth_method": "client_secret_post"}),
            )?;
            o.save_client(
                "expired",
                &json!({
                    "client_id": "expired", "token_endpoint_auth_method": "client_secret_post",
                    "client_secret_sha256": hash, "client_secret_expires_at": 1,
                }),
            )?;
            o.save_client("not-an-object", &json!("text"))
        })
        .unwrap();
    assert_eq!(
        refused(&[("client_id", "no-method")], None),
        "Unsupported auth method: None"
    );
    assert_eq!(
        refused(
            &[("client_id", "no-secret"), ("client_secret", "s3cret")],
            None
        ),
        "Client is registered for secret-based authentication but has no stored secret"
    );
    assert_eq!(
        refused(
            &[("client_id", "expired"), ("client_secret", "s3cret")],
            None
        ),
        "Client secret has expired"
    );
    assert_eq!(
        refused(&[("client_id", "not-an-object")], None),
        "Invalid client_id"
    );
}

#[test]
fn revocation_checks_the_client_and_leaves_other_clients_tokens_alone() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let (client, tokens) = issue(&oauth);
    let (other, others) = issue(&oauth);
    let secret = |c: &Value| c["client_secret"].as_str().unwrap().to_owned();
    let revoke = |as_client: &Value, pairs: &[(&str, &str)]| {
        let owner_secret = secret(as_client);
        let mut all = vec![
            ("client_id", id(as_client)),
            ("client_secret", owner_secret.as_str()),
        ];
        all.extend_from_slice(pairs);
        oauth.revoke(&params(&all), None)
    };
    let refused = |result: Result<(), Failure>| error_of(result.map(|()| Value::Null));

    // RFC 7009 names a client that can't authenticate differently.
    assert_eq!(
        refused(oauth.revoke(
            &params(&[
                ("token", "x"),
                ("client_id", id(&client)),
                ("client_secret", "wrong")
            ]),
            None
        )),
        (
            StatusCode::UNAUTHORIZED,
            "unauthorized_client",
            "Invalid client_secret".into()
        )
    );
    assert_eq!(
        refused(revoke(&client, &[("token_type_hint", "id_token")])),
        (
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "token: Field required\n\
                 token_type_hint: Input should be 'access_token' or 'refresh_token'"
                .into()
        )
    );

    // Another client's tokens: not an error, and not revoked.
    let access = others["access_token"].as_str().unwrap();
    let refresh_token = others["refresh_token"].as_str().unwrap();
    revoke(&client, &[("token", access)]).unwrap();
    revoke(
        &client,
        &[
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
        ],
    )
    .unwrap();
    assert!(oauth.verify_access(access).unwrap());
    refresh(&oauth, &other, refresh_token).unwrap();

    // Its own refresh token, with and without the hint saying so.
    let own = tokens["refresh_token"].as_str().unwrap();
    revoke(
        &client,
        &[("token", own), ("token_type_hint", "refresh_token")],
    )
    .unwrap();
    assert_eq!(
        error_of(refresh(&oauth, &client, own)).2,
        "refresh token does not exist"
    );
    let (again, more) = issue(&oauth);
    let unhinted = more["refresh_token"].as_str().unwrap();
    revoke(
        &again,
        &[("token", unhinted), ("token_type_hint", "access_token")],
    )
    .unwrap();
    assert_eq!(
        error_of(refresh(&oauth, &again, unhinted)).2,
        "refresh token does not exist"
    );
    // A token nobody issued is not an error either.
    revoke(&again, &[("token", "never-issued")]).unwrap();
}

#[test]
fn urls_too_long_or_not_urls_are_left_alone() {
    let long = format!("https://a.example/{}", "x".repeat(MAX_URL_FIELD));
    assert_eq!(normalise_url(&long), None);
    assert_eq!(redirect_uri(&long), None);
    assert_eq!(
        normalise_url("HTTPS://A.example").as_deref(),
        Some("https://a.example/")
    );
    assert_eq!(with_query("not a url", &[("error", "x")]), "not a url");
    // A listed http address answers for its default port too.
    let local = UrlSet::parse("http://localhost").unwrap();
    assert_eq!(local.for_host("localhost:80").issuer, "http://localhost/");
    // `*` with a Host no URL can be made from: this machine.
    let any = UrlSet::parse("*").unwrap();
    assert_eq!(any.for_host("not a host").issuer, "http://localhost/");
}

#[test]
fn a_full_client_table_of_live_clients_refuses_the_next_registration() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    store
        .with_oauth(|o| {
            for i in 0..CLIENT_LIMIT {
                o.save_client(&format!("c{i}"), &json!({"client_id": format!("c{i}")}))?;
            }
            Ok::<_, StoreError>(())
        })
        .unwrap();
    let refused = oauth
        .register(IP, br#"{"redirect_uris": ["https://a.example/cb"]}"#)
        .map(|_| Value::Null);
    assert_eq!(
        error_of(refused),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            "Too many registered clients; try again later".into()
        )
    );
    #[allow(clippy::redundant_closure_for_method_calls)]
    let count = store.with_oauth(|o| o.client_count()).unwrap();
    assert_eq!(count, CLIENT_LIMIT, "nobody live was purged to make room");
}

#[test]
fn a_flood_of_sign_in_starts_is_sent_back_to_the_client_as_unavailable() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["https://a.example/cb?tenant=2"]}"#,
    );
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    let ask = |ip: &str| {
        oauth
            .authorize(
                ip,
                &params(&[
                    ("client_id", id(&client)),
                    ("response_type", "code"),
                    ("code_challenge", &challenge),
                    ("state", "st"),
                ]),
            )
            .unwrap()
    };
    let address = "198.51.100.9";
    let mut last = None;
    for _ in 0..UNAUTHENTICATED_ATTEMPTS {
        let Authorize::Redirect(login) = ask(address) else {
            panic!("expected the login page");
        };
        last = Some(login);
    }
    let Authorize::Redirect(back) = ask(address) else {
        panic!("expected a redirect back to the client");
    };
    let sent: HashMap<String, String> = Url::parse(&back)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(sent["error"], "temporarily_unavailable");
    assert_eq!(
        sent["error_description"],
        "Too many sign-in attempts from this address; try again later"
    );
    assert_eq!(sent["tenant"], "2", "the redirect keeps its own query");
    assert_eq!(sent["state"], "st");
    // Another address still gets the login page.
    assert!(matches!(ask("198.51.100.10"), Authorize::Redirect(l) if l.contains("/oauth/login")));

    // A redirect that already has a query gains the code after it.
    let login = last.unwrap();
    let session = login.split("session=").nth(1).unwrap();
    let back = oauth.complete_sign_in(session).unwrap().unwrap();
    assert!(
        back.starts_with("https://a.example/cb?tenant=2&code=") && back.ends_with("&state=st"),
        "{back}"
    );
}

#[test]
fn a_stored_client_is_read_with_6x_defaults_and_the_assertion_grant_is_never_served() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    store
        .with_oauth(|o| {
            // No grant types recorded: the two every client had.
            o.save_client(
                "bare",
                &json!({"client_id": "bare", "token_endpoint_auth_method": "none"}),
            )?;
            o.save_client(
                "asserting",
                &json!({
                    "client_id": "asserting", "token_endpoint_auth_method": "none",
                    "grant_types": ["authorization_code", JWT_BEARER],
                }),
            )
        })
        .unwrap();
    let ask = |pairs: &[(&str, &str)]| error_of(oauth.token("", &params(pairs), None));
    assert_eq!(
        ask(&[
            ("client_id", "bare"),
            ("grant_type", "refresh_token"),
            ("refresh_token", "x")
        ])
        .2,
        "refresh token does not exist"
    );
    assert_eq!(
        ask(&[
            ("client_id", "bare"),
            ("grant_type", JWT_BEARER),
            ("assertion", "a.b.c")
        ])
        .1,
        "unsupported_grant_type"
    );
    assert_eq!(
        ask(&[
            ("client_id", "asserting"),
            ("grant_type", JWT_BEARER),
            ("assertion", "a.b.c")
        ]),
        (
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "The JWT bearer grant is not supported by this authorization server".into()
        )
    );
}

#[test]
fn a_refresh_token_from_before_the_cap_was_recorded_gets_a_fresh_one() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 0);
    let client = confidential(&oauth);
    store
        .with_oauth(|o| {
            o.save_token(
                TokenKind::Refresh,
                "old-refresh-token",
                &json!({
                    "client_id": id(&client), "resource": "https://mcp.example.com/mcp",
                    "scopes": ["omnimem"],
                }),
                now() + 60.0,
            )
        })
        .unwrap();
    let tokens = refresh(&oauth, &client, "old-refresh-token").unwrap();
    let renewed = store
        .with_oauth(|o| {
            o.token(
                TokenKind::Refresh,
                tokens["refresh_token"].as_str().unwrap(),
            )
        })
        .unwrap()
        .unwrap();
    let cap = renewed["absolute_expires_at"].as_f64().unwrap() - now();
    let max = oauth.config.refresh_max_seconds as f64;
    assert!((max - 5.0..=max).contains(&cap), "{cap}");
}

/// A subscriber that enables INFO events, so the fields the `info!` calls
/// build are evaluated: with nobody listening, tracing skips them.
fn listening() -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(std::io::sink)
            .finish(),
    )
}

#[test]
fn logged_events_evaluate_their_fields_while_a_client_is_served() {
    let _listening = listening();
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    // Scopes beyond the one there is are dropped from the registration
    // and logged as ignored; a client with no name is logged as "unnamed".
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "scope": "openid profile omnimem"}"#,
    );
    assert_eq!(client["scope"], "omnimem");
    assert!(client.get("client_name").is_none());
    let code = sign_in(&oauth, &client);
    let tokens = exchange(&oauth, &client, &code, VERIFIER).unwrap();
    let original = tokens["refresh_token"].as_str().unwrap();
    let first = refresh(&oauth, &client, original).unwrap();
    // The replay inside the grace window is logged too.
    assert_eq!(refresh(&oauth, &client, original).unwrap(), first);
    oauth
        .revoke(
            &params(&[
                ("token", tokens["access_token"].as_str().unwrap()),
                ("client_id", id(&client)),
                ("client_secret", client["client_secret"].as_str().unwrap()),
            ]),
            None,
        )
        .unwrap();
}

#[test]
fn a_wildcard_base_url_answers_a_loopback_host_over_plain_http() {
    assert!(is_loopback_authority("[::1]:8443"));
    assert!(is_loopback_authority("[::1]"));
    assert!(is_loopback_authority("127.0.0.1:8765"));
    assert!(is_loopback_authority("localhost"));
    assert!(!is_loopback_authority("[2001:db8::1]:443"));
    assert!(!is_loopback_authority("mcp.example.com:8443"));
    let oauth = OAuth::new(
        OAuthConfig::new("*", "admin", password()),
        Arc::new(Store::open_in_memory().unwrap()),
    )
    .unwrap();
    assert!(
        oauth
            .resource_metadata_url("[::1]:9000")
            .starts_with("http://[::1]:9000/")
    );
    assert!(
        oauth
            .resource_metadata_url("mcp.example.com")
            .starts_with("https://mcp.example.com/")
    );
    // No Host at all: this machine.
    assert!(
        oauth
            .resource_metadata_url("")
            .starts_with("http://localhost/")
    );
}

#[test]
fn a_store_failure_while_revoking_is_not_an_oauth_error() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let oauth = provider(store.clone(), 120);
    store
        .with_oauth(|o| {
            o.save_client("broken", &json!({"client_id": "broken"}))?;
            // The table CHECKs json_valid(info); plant the corrupt row
            // with the check off on this connection.
            o.conn_for_tests()
                .execute_batch("PRAGMA ignore_check_constraints = ON;")?;
            o.conn_for_tests().execute(
                "UPDATE oauth_clients SET info = 'not json' WHERE client_id = 'broken'",
                [],
            )?;
            Ok::<_, StoreError>(())
        })
        .unwrap();
    // The client record can't be parsed, so the failure is the store's,
    // and revocation's renaming of a failed client authentication leaves
    // it alone.
    let result = oauth.revoke(
        &params(&[
            ("token", "x"),
            ("client_id", "broken"),
            ("client_secret", "s3cret"),
        ]),
        None,
    );
    assert!(matches!(result, Err(Failure::Store(_))));
}

#[test]
fn a_redirect_uri_that_is_not_a_url_at_all_is_refused() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let refused = |body: &str| match oauth.register(IP, body.as_bytes()) {
        Err(Failure::OAuth { description, .. }) => description,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert!(
        refused(r#"{"redirect_uris": ["not a url"]}"#).contains("redirect_uris.0"),
        "a relative string is not a URL"
    );
}

#[test]
fn basic_authentication_with_an_undecodable_percent_escape_is_refused() {
    let oauth = provider(Arc::new(Store::open_in_memory().unwrap()), 120);
    let client = register(
        &oauth,
        r#"{"redirect_uris": ["https://claude.ai/api/mcp/auth_callback"], "token_endpoint_auth_method": "client_secret_basic"}"#,
    );
    let code = sign_in(&oauth, &client);
    let header = format!("Basic {}", STANDARD.encode("user%FF:secret"));
    let form = params(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("client_id", id(&client)),
        ("redirect_uri", CALLBACK),
        ("code_verifier", VERIFIER),
    ]);
    let (_, error, description) = error_of(oauth.token("", &form, Some(&header)));
    assert_eq!(error, "invalid_client");
    assert_eq!(description, "Invalid Basic authentication header");
}

#[test]
fn sign_in_limits_count_the_tunnels_visitors_and_nobody_elses_word() {
    use axum::extract::ConnectInfo;
    let request = |visitor: Option<&str>, tunnel: bool| {
        let mut builder = axum::http::Request::post("/oauth/login").extension(ConnectInfo(
            "127.0.0.1:50000".parse::<std::net::SocketAddr>().unwrap(),
        ));
        if let Some(visitor) = visitor {
            builder = builder.header("cf-connecting-ip", visitor);
        }
        if tunnel {
            builder = builder.extension(omnimem_core::tunnel::ThroughTunnel);
        }
        builder.body(axum::body::Body::empty()).unwrap()
    };
    // Through the tunnel each visitor is their own address.
    assert_eq!(
        routes::client_ip(&request(Some("203.0.113.9"), true)),
        "203.0.113.9"
    );
    assert_eq!(
        routes::client_ip(&request(Some("198.51.100.4"), true)),
        "198.51.100.4"
    );
    // Without one it can name, the peer, as everywhere else.
    assert_eq!(routes::client_ip(&request(None, true)), "127.0.0.1");
    assert_eq!(
        routes::client_ip(&request(Some("not an ip"), true)),
        "127.0.0.1"
    );
    // On the main listener the header is anybody's, and counts for nothing.
    assert_eq!(
        routes::client_ip(&request(Some("203.0.113.9"), false)),
        "127.0.0.1"
    );
}

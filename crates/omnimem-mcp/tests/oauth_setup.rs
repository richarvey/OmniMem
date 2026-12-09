//! `OAuthSetup::from_env`: what the environment says about OAuth.
//!
//! Tests run in parallel threads of one process and the environment is the
//! process's, so a test that needs a setting holds [`Settings`] for as long
//! as it reads any. Every OAuth setting is unset first, so what the machine
//! running the tests has set doesn't leak in, and put back as it was
//! afterwards.

use std::ffi::OsString;
use std::sync::{Mutex, MutexGuard};

use omnimem_mcp::{OAuthConfig, OAuthSetup};

static ENV: Mutex<()> = Mutex::new(());

/// Every setting `OAuthSetup::from_env` reads.
const NAMES: [&str; 8] = [
    "OAUTH_ENABLED",
    "OAUTH_ADMIN_USER",
    "OAUTH_ADMIN_PASSWORD",
    "OAUTH_BASE_URL",
    "OAUTH_REFRESH_MAX_DAYS",
    "OAUTH_REFRESH_GRACE_SECONDS",
    "OAUTH_LOGIN_MAX_ATTEMPTS",
    "OAUTH_LOGIN_WINDOW_SECONDS",
];

struct Settings {
    before: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl Settings {
    /// Only these settings, until the value is dropped.
    fn only(values: &[(&str, &str)]) -> Self {
        let lock = ENV
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = NAMES
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        for name in NAMES {
            // SAFETY: every test that reads or sets these holds `ENV`.
            unsafe { std::env::remove_var(name) };
        }
        for (name, value) in values {
            assert!(NAMES.contains(name), "{name} is not one of the settings");
            // SAFETY: as above.
            unsafe { std::env::set_var(name, value) };
        }
        Self {
            before,
            _lock: lock,
        }
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        for (name, value) in &self.before {
            // SAFETY: the lock is still held; it is released after this.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// The settings of an OAuth server that can start, with the flag as given.
fn enabled(flag: &str) -> Vec<(&str, &str)> {
    vec![
        ("OAUTH_ENABLED", flag),
        ("OAUTH_ADMIN_USER", "admin"),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", "https://mcp.example.com"),
    ]
}

#[test]
fn an_unset_or_unrecognised_flag_leaves_oauth_off() {
    {
        let _env = Settings::only(&[]);
        assert_eq!(OAuthSetup::from_env(), OAuthSetup::Off);
    }
    {
        let _env = Settings::only(&[("OAUTH_ENABLED", "false")]);
        assert_eq!(OAuthSetup::from_env(), OAuthSetup::Off);
    }
}

#[test]
fn enabled_without_the_admin_credentials_is_invalid() {
    let _env = Settings::only(&[("OAUTH_ENABLED", "yes")]);
    assert_eq!(
        OAuthSetup::from_env(),
        OAuthSetup::Invalid(
            "OAUTH_ENABLED is on but OAUTH_ADMIN_USER or OAUTH_ADMIN_PASSWORD is missing".into()
        )
    );
}

#[test]
fn enabled_with_a_blank_admin_user_reads_as_missing() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", "1"),
        ("OAUTH_ADMIN_USER", ""),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", "https://mcp.example.com"),
    ]);
    assert!(matches!(
        OAuthSetup::from_env(),
        OAuthSetup::Invalid(problem)
            if problem.contains("OAUTH_ADMIN_USER or OAUTH_ADMIN_PASSWORD is missing")
    ));
}

#[test]
fn enabled_without_a_base_url_is_invalid() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", "true"),
        ("OAUTH_ADMIN_USER", "admin"),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
    ]);
    let setup = OAuthSetup::from_env();
    let OAuthSetup::NoBaseUrl(config) = &setup else {
        panic!("expected OAuth without an address: {setup:?}");
    };
    assert_eq!(config.base_url, "");
    assert_eq!(config.admin_user, "admin");
    assert_eq!(
        setup.problem().as_deref(),
        Some(
            "OAUTH_ENABLED is on but OAUTH_BASE_URL is missing: set it to the address clients \
             reach OmniMem at, such as https://mcp.example.com"
        )
    );
}

/// What the app does with OmniMem Cloud's tunnel's address when
/// `OAUTH_BASE_URL` is empty: OAuth comes on there, if it can be served.
#[test]
fn an_address_given_to_oauth_without_one_turns_it_on() {
    let missing = OAuthSetup::NoBaseUrl(OAuthConfig::new("", "admin", "secret"));
    assert_eq!(
        missing
            .clone()
            .reached_at("https://keen-beaver-t.omnimem.cloud"),
        OAuthSetup::On(OAuthConfig::new(
            "https://keen-beaver-t.omnimem.cloud",
            "admin",
            "secret"
        ))
    );
    assert_eq!(
        missing.reached_at("http://keen-beaver-t.omnimem.cloud"),
        OAuthSetup::Invalid(
            "OAUTH_BASE_URL=http://keen-beaver-t.omnimem.cloud must use https (plain http only \
             for localhost)"
                .into()
        )
    );
    // A setup with an address, or none at all, is left as it is.
    let on = OAuthSetup::On(OAuthConfig::new(
        "https://mcp.example.com",
        "admin",
        "secret",
    ));
    assert_eq!(
        on.clone().reached_at("https://keen-beaver-t.omnimem.cloud"),
        on
    );
    assert_eq!(
        OAuthSetup::Off.reached_at("https://keen-beaver-t.omnimem.cloud"),
        OAuthSetup::Off
    );
    assert_eq!(on.problem(), None);
}

#[test]
fn one_more_address_is_listed_once_and_after_the_others() {
    let mut config = OAuthConfig::new("https://mcp.example.com", "admin", "secret");
    config.also_at("https://keen-beaver-t.omnimem.cloud");
    assert_eq!(
        config.base_url,
        "https://mcp.example.com, https://keen-beaver-t.omnimem.cloud"
    );
    for again in [
        "https://keen-beaver-t.omnimem.cloud",
        "https://KEEN-beaver-t.omnimem.cloud/",
    ] {
        config.also_at(again);
        assert_eq!(
            config.base_url, "https://mcp.example.com, https://keen-beaver-t.omnimem.cloud",
            "{again}"
        );
    }
    let mut any = OAuthConfig::new("*", "admin", "secret");
    any.also_at("https://keen-beaver-t.omnimem.cloud");
    assert_eq!(any.base_url, "*, https://keen-beaver-t.omnimem.cloud");
}

#[test]
fn enabled_with_a_base_url_that_cannot_be_served_is_invalid() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", "true"),
        ("OAUTH_ADMIN_USER", "admin"),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", "http://mcp.example.com"),
    ]);
    assert_eq!(
        OAuthSetup::from_env(),
        OAuthSetup::Invalid(
            "OAUTH_BASE_URL=http://mcp.example.com must use https (plain http only for localhost)"
                .into()
        )
    );
}

#[test]
fn enabled_with_everything_set_turns_oauth_on_with_the_6x_defaults() {
    for flag in ["1", "yes", "TRUE"] {
        let _env = Settings::only(&enabled(flag));
        assert_eq!(
            OAuthSetup::from_env(),
            OAuthSetup::On(OAuthConfig {
                base_url: "https://mcp.example.com".into(),
                admin_user: "admin".into(),
                admin_password: "secret".into(),
                refresh_max_seconds: 30 * 86_400,
                refresh_grace_seconds: 120,
                login_max_attempts: 10,
                login_window_seconds: 900,
            }),
            "{flag}"
        );
    }
}

#[test]
fn values_are_trimmed() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", " true "),
        ("OAUTH_ADMIN_USER", " admin "),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", " https://mcp.example.com "),
    ]);
    let OAuthSetup::On(config) = OAuthSetup::from_env() else {
        panic!("expected OAuth to be on");
    };
    assert_eq!(config.base_url, "https://mcp.example.com");
    assert_eq!(config.admin_user, "admin");
}

#[test]
fn the_numeric_settings_are_clamped_to_their_caps() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", "true"),
        ("OAUTH_ADMIN_USER", "admin"),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", "https://mcp.example.com"),
        ("OAUTH_REFRESH_MAX_DAYS", "500"),
        ("OAUTH_REFRESH_GRACE_SECONDS", "not a number"),
        ("OAUTH_LOGIN_MAX_ATTEMPTS", "-3"),
        ("OAUTH_LOGIN_WINDOW_SECONDS", "40000000"),
    ]);
    let OAuthSetup::On(config) = OAuthSetup::from_env() else {
        panic!("expected OAuth to be on");
    };
    assert_eq!(config.refresh_max_seconds, 90 * 86_400, "above the cap");
    assert_eq!(
        config.refresh_grace_seconds, 120,
        "not a whole number falls back to the default"
    );
    assert_eq!(config.login_max_attempts, 0, "raised to the floor");
    assert_eq!(config.login_window_seconds, 31_536_000, "above the cap");
}

#[test]
fn a_whole_number_below_the_floor_is_raised_to_it() {
    let _env = Settings::only(&[
        ("OAUTH_ENABLED", "true"),
        ("OAUTH_ADMIN_USER", "admin"),
        ("OAUTH_ADMIN_PASSWORD", "secret"),
        ("OAUTH_BASE_URL", "https://mcp.example.com"),
        ("OAUTH_REFRESH_MAX_DAYS", "0"),
    ]);
    let OAuthSetup::On(config) = OAuthSetup::from_env() else {
        panic!("expected OAuth to be on");
    };
    assert_eq!(config.refresh_max_seconds, 86_400);
}

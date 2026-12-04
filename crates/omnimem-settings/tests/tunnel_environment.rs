//! `/tunnel/remove` when the tunnel's config is named in OmniMem's own
//! environment, which the settings file can't override. A binary of its
//! own, since it sets that variable for the whole process.

#[allow(dead_code)]
#[path = "edges/support.rs"]
mod support;

use support::{get, panel, post, scratch};

#[tokio::test]
async fn removing_says_so_when_the_environment_still_names_a_tunnel() {
    let (panel, _engine) = panel();
    let scratch = scratch("tunnel-environment");
    let settings = scratch.0.join("omnimem.env");
    let conf = scratch.0.join("by-hand.conf");
    std::fs::write(
        &settings,
        format!("WIREGUARD_CONFIG_FILE={}\n", conf.display()),
    )
    .unwrap();
    panel.set_settings_path(settings.clone());
    panel.set_data_dir(scratch.0.clone());
    // SAFETY: this binary has this one test, so nothing reads it meanwhile.
    unsafe { std::env::set_var("WIREGUARD_CONFIG_FILE", &conf) };

    let response = post(&panel, "/tunnel/remove", "").await;
    let to = response.headers()["location"].to_str().unwrap().to_owned();
    assert!(to.contains("error="), "not reported as done: {to}");
    assert!(to.contains("environment"), "{to}");
    let left = std::fs::read_to_string(&settings).unwrap();
    assert!(
        !left
            .lines()
            .any(|l| l.starts_with("WIREGUARD_CONFIG_FILE=/")),
        "still taken out of the file: {left}"
    );
    let _ = get(&panel, "/tunnel").await;
    // SAFETY: as when it was set: this binary has this one test.
    unsafe { std::env::remove_var("WIREGUARD_CONFIG_FILE") };
}

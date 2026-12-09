use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

use super::*;

const TUNNEL: &str = "6FF42AE2-765D-4ADF-8112-31C55C1551EF";
// Made up: base64 of a JSON object shaped like Cloudflare's, never a real one.
const TOKEN: &str = "eyJhIjoiMDAwMCIsInQiOiI2ZmY0MmFlMiIsInMiOiJub3QtYS1zZWNyZXQifQ==";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omnimem-cloud-tunnel-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The control plane's half: a signing key, and an instance enrolled
/// against it.
struct Plane {
    signer: Ed25519KeyPair,
    enrolment: Enrolment,
}

fn plane() -> Plane {
    let signer = Ed25519KeyPair::generate().unwrap();
    let mut enrolment: Enrolment = serde_json::from_value(serde_json::json!({
        "url": "http://127.0.0.1:1",
        "instance_id": "inst_test",
        "enrolled_at": 1,
        "key": URL_SAFE_NO_PAD.encode(Ed25519KeyPair::generate().unwrap().to_pkcs8().unwrap().as_ref()),
    }))
    .unwrap();
    enrolment.offers_key = Some(URL_SAFE_NO_PAD.encode(signer.public_key().as_ref()));
    Plane { signer, enrolment }
}

fn offer(serial: u64) -> Offer {
    Offer {
        v: 2,
        serial,
        kind: "cloudflared".into(),
        tunnel_id: TUNNEL.into(),
        token: TOKEN.into(),
        public_url: "https://Brave-Otter.tunnel.omnimem.cloud/".into(),
    }
}

/// Seal and sign some JSON as the control plane would, for the instance
/// whose public key and id are given.
fn seal_json(
    plane: &Plane,
    instance_public: &[u8],
    instance_id: &str,
    json: &serde_json::Value,
) -> Envelope {
    let one_time = agreement::PrivateKey::generate(&X25519).unwrap();
    let ephemeral = one_time.compute_public_key().unwrap().as_ref().to_vec();
    let key = agreement::agree(
        &one_time,
        agreement::UnparsedPublicKey::new(&X25519, instance_public),
        anyhow!("agree"),
        |shared| sealing_key(shared, &ephemeral, instance_public),
    )
    .unwrap();
    let nonce = [7u8; 12];
    let mut sealed = serde_json::to_vec(json).unwrap();
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(instance_id.as_bytes()),
        &mut sealed,
    )
    .unwrap();
    let signature = plane
        .signer
        .sign(&signed_message(instance_id, &ephemeral, &nonce, &sealed));
    Envelope {
        ephemeral: URL_SAFE_NO_PAD.encode(&ephemeral),
        nonce: URL_SAFE_NO_PAD.encode(nonce),
        sealed: URL_SAFE_NO_PAD.encode(&sealed),
        signature: URL_SAFE_NO_PAD.encode(signature.as_ref()),
    }
}

fn seal(plane: &Plane, instance_public: &[u8], instance_id: &str, offer: &Offer) -> Envelope {
    seal_json(
        plane,
        instance_public,
        instance_id,
        &serde_json::to_value(offer).unwrap(),
    )
}

#[test]
fn the_tunnel_key_is_made_once_and_kept_private() {
    let dir = scratch("key");
    let first = TunnelKey::load_or_make(&dir).unwrap();
    let again = TunnelKey::load_or_make(&dir).unwrap();
    assert_eq!(first.public, again.public);
    assert_eq!(first.public_text().len(), 44);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(key_path(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    std::fs::write(key_path(&dir), "not a key").unwrap();
    assert!(
        TunnelKey::load_or_make(&dir).is_err(),
        "never silently replaced"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_version_2_cloudflared_offer_opens_and_is_put_in_force() {
    let dir = scratch("apply");
    let plane = plane();
    let key = TunnelKey::load_or_make(&dir).unwrap();
    let envelope = seal(&plane, &key.public, "inst_test", &offer(3));
    let opened = open(&plane.enrolment, &key, &envelope).unwrap();
    assert!(opened == offer(3));
    // Its Debug never shows the token.
    assert!(!format!("{opened:?}").contains(TOKEN));

    let asked = apply(&dir, &opened).unwrap();
    let Asked::Applied(now) = asked else {
        panic!("not applied: {asked:?}")
    };
    assert_eq!(
        (
            now.serial,
            now.tunnel_id.as_str(),
            now.public_url.as_str(),
            now.withdrawn
        ),
        (
            3,
            "6ff42ae2-765d-4adf-8112-31c55c1551ef",
            "https://brave-otter.tunnel.omnimem.cloud",
            false
        )
    );
    assert_eq!(applied(&dir), Some(now.clone()));
    // The token is kept apart, its owner's alone, and never in the record.
    assert_eq!(in_force(&dir), Some((now, TOKEN.to_owned())));
    let record = std::fs::read_to_string(applied_path(&dir)).unwrap();
    assert!(!record.contains(TOKEN), "{record}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(token_path(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lower_serial_is_ignored_and_a_withdrawn_offer_stays_withdrawn() {
    let dir = scratch("serial");
    apply(&dir, &offer(5)).unwrap();
    // The same offer again changes nothing; an older one is refused.
    assert_eq!(apply(&dir, &offer(5)).unwrap(), Asked::Unchanged);
    let older = apply(&dir, &offer(4)).unwrap_err().to_string();
    assert!(older.contains("older"), "{older}");
    assert_eq!(applied(&dir).unwrap().serial, 5);

    // Withdrawn, the token goes and the offer is marked, so neither it nor
    // an older one can be played back in; a newer serial is taken.
    withdraw(&dir).unwrap();
    assert!(!token_path(&dir).exists() && in_force(&dir).is_none());
    assert!(applied(&dir).unwrap().withdrawn);
    assert!(apply(&dir, &offer(4)).is_err());
    let replayed = apply(&dir, &offer(5)).unwrap_err().to_string();
    assert!(replayed.contains("withdrawn"), "{replayed}");
    assert!(!token_path(&dir).exists());
    assert!(matches!(apply(&dir, &offer(6)).unwrap(), Asked::Applied(_)));

    // Taken down from this side, the same offer brings it back.
    local_disable(&dir).unwrap();
    assert!(in_force(&dir).is_none());
    assert!(matches!(apply(&dir, &offer(6)).unwrap(), Asked::Applied(_)));
    assert!(in_force(&dir).is_some());

    forget(&dir);
    assert!(!key_path(&dir).exists() && applied(&dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_token_a_failed_write_left_behind_is_written_again_and_never_run() {
    let dir = scratch("repair");
    apply(&dir, &offer(5)).unwrap();
    std::fs::write(token_path(&dir), "a-stale-token").unwrap();
    assert!(in_force(&dir).is_none(), "a token that isn't the record's");
    assert!(matches!(apply(&dir, &offer(5)).unwrap(), Asked::Applied(_)));
    assert_eq!(in_force(&dir).unwrap().1, TOKEN);
    std::fs::remove_file(token_path(&dir)).unwrap();
    assert!(matches!(apply(&dir, &offer(5)).unwrap(), Asked::Applied(_)));
    assert_eq!(apply(&dir, &offer(5)).unwrap(), Asked::Unchanged);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_version_1_or_unknown_offer_is_refused_with_a_word_to_update() {
    let dir = scratch("v1");
    let plane = plane();
    let key = TunnelKey::load_or_make(&dir).unwrap();
    // What 7.2.0's release candidates were offered.
    let wireguard = serde_json::json!({
        "serial": 3, "address": "10.66.0.7/32", "server_public_key": "x",
        "endpoint": "wg.omnimem.cloud:51820", "allowed_ips": ["10.66.0.1/32"],
        "preshared_key": null, "public_url": "https://brave-otter.tunnel.omnimem.cloud",
    });
    let mut future = serde_json::to_value(offer(4)).unwrap();
    future["v"] = 3.into();
    let mut other_kind = serde_json::to_value(offer(4)).unwrap();
    other_kind["kind"] = "wireguard".into();
    for json in [wireguard, future, other_kind] {
        let envelope = seal_json(&plane, &key.public, "inst_test", &json);
        let problem = open(&plane.enrolment, &key, &envelope)
            .unwrap_err()
            .to_string();
        assert!(problem.contains("update OmniMem"), "{problem}");
    }
    // A field this OmniMem doesn't know is not quietly dropped.
    let mut extra = serde_json::to_value(offer(1)).unwrap();
    extra["post_up"] = "touch /tmp/x".into();
    let envelope = seal_json(&plane, &key.public, "inst_test", &extra);
    let problem = open(&plane.enrolment, &key, &envelope)
        .unwrap_err()
        .to_string();
    assert!(
        problem.contains("isn't one this OmniMem knows"),
        "{problem}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_token_that_cant_be_removed_is_not_reported_gone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("stuck");
    apply(&dir, &offer(1)).unwrap();
    let folder = dir.join("cloud");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let stuck = withdraw(&dir);
    let disabled = local_disable(&dir);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Root may remove it anyway; anyone else is told it couldn't.
    if token_path(&dir).exists() {
        assert!(stuck.unwrap_err().to_string().contains("removing"));
        assert!(disabled.is_err());
    }
    assert!(withdraw(&dir).is_ok(), "not there is fine");
    assert!(withdraw(&dir).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_offer_that_arrives_after_leaving_is_not_put_in_force() {
    let dir = scratch("left");
    // No enrolment in this folder: as after `omnimem cloud leave`.
    assert!(enrolment_gone(&dir));
    apply(&dir, &offer(1)).unwrap();
    // What `ask` does when the instance has left meanwhile.
    if enrolment_gone(&dir) {
        forget(&dir);
    }
    assert!(!token_path(&dir).exists() && applied(&dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_wireguard_offer_left_behind_goes() {
    let dir = scratch("leftovers");
    let cloud = dir.join("cloud");
    std::fs::create_dir_all(&cloud).unwrap();
    std::fs::write(cloud.join("omnimem.conf"), "[Interface]\nPrivateKey = x\n").unwrap();
    std::fs::write(
        cloud.join("tunnel.json"),
        r#"{"serial":9,"public_url":"https://a.example"}"#,
    )
    .unwrap();
    std::fs::write(key_path(&dir), STANDARD.encode([3u8; 32])).unwrap();
    forget_wireguard(&dir);
    assert!(!cloud.join("omnimem.conf").exists() && !cloud.join("tunnel.json").exists());
    // The sealing key carries over, and so does nothing of the old serial.
    assert!(key_path(&dir).exists() && applied(&dir).is_none());
    assert!(matches!(apply(&dir, &offer(1)).unwrap(), Asked::Applied(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn writers_of_the_same_file_never_share_a_half_written_one() {
    let dir = scratch("writers");
    let path = dir.join("cloud").join("cloudflared.json");
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                for _ in 0..25 {
                    keep_private(&path, format!("{i}").repeat(4096).as_bytes()).unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    // Whole, from one writer, and nothing left beside it.
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.len(), 4096);
    assert!(text.chars().all(|c| c == text.chars().next().unwrap()));
    let left: Vec<_> = std::fs::read_dir(dir.join("cloud"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["cloudflared.json"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_offer_of_the_wrong_sizes_is_refused_before_its_signature_is_checked() {
    let dir = scratch("sizes");
    let plane = plane();
    let key = TunnelKey::load_or_make(&dir).unwrap();
    let mut short_key = seal(&plane, &key.public, "inst_test", &offer(1));
    short_key.ephemeral = URL_SAFE_NO_PAD.encode([1u8; 31]);
    let problem = open(&plane.enrolment, &key, &short_key)
        .unwrap_err()
        .to_string();
    assert!(problem.contains("isn't an X25519 key"), "{problem}");
    let mut long_nonce = seal(&plane, &key.public, "inst_test", &offer(1));
    long_nonce.nonce = URL_SAFE_NO_PAD.encode([1u8; 24]);
    let problem = open(&plane.enrolment, &key, &long_nonce)
        .unwrap_err()
        .to_string();
    assert!(problem.contains("nonce"), "{problem}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_offer_that_isnt_the_control_planes_or_isnt_for_us_is_refused() {
    let dir = scratch("refuse");
    let plane = plane();
    let key = TunnelKey::load_or_make(&dir).unwrap();
    let refused = |enrolment: &Enrolment, envelope: &Envelope, why: &str| {
        let problem = open(enrolment, &key, envelope).unwrap_err().to_string();
        assert!(problem.contains(why), "{why:?} not in {problem:?}");
    };
    let good = seal(&plane, &key.public, "inst_test", &offer(1));

    // Signed by somebody else.
    let stranger = self::plane();
    refused(&stranger.enrolment, &good, "isn't signed by OmniMem Cloud");
    // An enrolment that was given no key takes nothing.
    let mut keyless = plane.enrolment.clone();
    keyless.offers_key = None;
    refused(&keyless, &good, "no key to check");
    // Changed on the way: a bad signature.
    let mut changed = seal(&plane, &key.public, "inst_test", &offer(1));
    changed.sealed = URL_SAFE_NO_PAD.encode([0u8; 64]);
    refused(&plane.enrolment, &changed, "isn't signed by OmniMem Cloud");
    let mut forged = seal(&plane, &key.public, "inst_test", &offer(1));
    forged.signature = URL_SAFE_NO_PAD.encode([9u8; 64]);
    refused(&plane.enrolment, &forged, "isn't signed by OmniMem Cloud");
    // Properly signed, but sealed to another instance's key, or id.
    let other = TunnelKey::load_or_make(&scratch("refuse-other")).unwrap();
    let theirs = seal(&plane, &other.public, "inst_test", &offer(1));
    refused(&plane.enrolment, &theirs, "isn't sealed to this instance");
    let mut renamed = plane.enrolment.clone();
    renamed.instance_id = "inst_other".into();
    refused(&renamed, &good, "isn't signed by OmniMem Cloud");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_field_is_checked_before_anything_is_kept() {
    let dir = scratch("fields");
    let bad = |change: &dyn Fn(&mut Offer)| {
        let mut offer = offer(1);
        change(&mut offer);
        assert!(apply(&dir, &offer).is_err());
        assert!(!token_path(&dir).exists(), "nothing written");
        assert!(applied(&dir).is_none(), "nothing written");
    };
    bad(&|o| o.token = format!("{TOKEN} --url http://evil.example"));
    bad(&|o| o.token = "line\nbreak".into());
    bad(&|o| o.token = String::new());
    bad(&|o| o.token = "x".repeat(5000));
    bad(&|o| o.tunnel_id = "not-a-uuid".into());
    bad(&|o| o.tunnel_id = "6ff42ae2-765d-4adf-8112-31c55c1551eg".into());
    bad(&|o| o.public_url = "http://plain.example".into());
    bad(&|o| o.public_url = "https://a.example/path?x".into());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn it_asks_every_minute_unless_told_otherwise_and_never_too_often() {
    assert_eq!(ask_again(None), Duration::from_secs(60));
    assert_eq!(ask_again(Some(15)), Duration::from_secs(15));
    assert_eq!(ask_again(Some(300)), Duration::from_secs(300));
    // A control plane can't make an instance hammer it, or go quiet for good.
    assert_eq!(ask_again(Some(0)), Duration::from_secs(15));
    assert_eq!(ask_again(Some(u64::MAX)), Duration::from_secs(3600));
}

#[test]
fn asking_is_on_unless_the_setting_says_otherwise() {
    let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, None)]);
    assert!(enabled());
    drop(_env);
    for off in ["false", "0", "No", " off "] {
        let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, Some(off.as_ref()))]);
        assert!(!enabled(), "{off}");
    }
    let _env = crate::TestEnv::set(&[(CLOUD_TUNNEL, Some("true".as_ref()))]);
    assert!(enabled());
}

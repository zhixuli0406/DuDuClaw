use super::*;
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddr};

fn step() -> Value {
    json!({"type":"webhook","destination":"inventory","revision":"a".repeat(64),"fields":["state"]})
}
fn policy() -> Registration {
    serde_json::from_value(json!({
        "destination":"inventory","nonce":"b".repeat(64),"event":"task_updated","admin":"operator",
        "url":"https://inventory.example.invalid:8443/events",
        "network":{"scope":"private","address":"10.20.30.40","leaf_sha256":digest(b"synthetic")},
        "fields":[{"name":"state","kind":"Text","path":"task.status"}]
    }))
    .unwrap()
}
#[test]
fn action_cannot_supply_transport_or_bypass_approval() {
    assert!(validate_step(&step()).is_ok());
    for key in [
        "url",
        "headers",
        "method",
        "bearer",
        "bearer_source",
        "use_bearer",
        "network",
        "require_approval",
    ] {
        let mut a = step();
        a[key] = json!(true);
        assert!(validate_step(&a).is_err());
    }
    let mut a = step();
    a["fields"] = json!(["state", "state"]);
    assert!(validate_step(&a).is_err());
}
#[test]
fn registration_pins_event_editor_destination_and_projection() {
    let r = policy();
    let mut s = selection(&step()).unwrap();
    assert!(r.authorize(&s, "task_updated", "operator").is_some());
    assert!(r.authorize(&s, "task_created", "operator").is_none());
    assert!(r.authorize(&s, "task_updated", "member").is_none());
    s.destination = "other".into();
    assert!(r.authorize(&s, "task_updated", "operator").is_none());
    s.destination = r.destination.clone();
    s.fields.push("title".into());
    assert!(r.authorize(&s, "task_updated", "operator").is_none());
}
#[cfg(unix)]
#[test]
fn registration_missing_changed_unsafe_or_revoked_denies() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let dir = home.join("managed-webhooks");
    let path = dir.join("inventory.json");
    let data = b"synthetic registration";
    let mut s = selection(&step()).unwrap();
    s.revision = digest(data);
    let read = || read_registration(&s, &s.revision, home);
    assert!(read().is_none());
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&path, data).unwrap();
    for mode in [0o644, 0o640, 0o660, 0o606] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(read().is_none());
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(read().is_some());
    assert!(read_registration(&s, &digest(b"other"), home).is_none());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o720)).unwrap();
    assert!(read().is_none());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let workspace = home.join("agents");
    std::fs::rename(&dir, &workspace).unwrap();
    symlink(&workspace, &dir).unwrap();
    assert!(read().is_none());
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&workspace, &dir).unwrap();
    std::fs::hard_link(&path, home.join("duplicate")).unwrap();
    assert!(read().is_none());
    std::fs::remove_file(home.join("duplicate")).unwrap();
    std::fs::write(&path, b"new policy").unwrap();
    assert!(read().is_none());
    std::fs::remove_file(&path).unwrap();
    assert!(read().is_none());
}

#[test]
fn bearer_must_never_be_inline() {
    let inline = json!({"destination":"inventory","nonce":"b".repeat(64),"event":"task_updated","admin":"operator",
        "url":"https://inventory.example.invalid/events","network":{"scope":"public","addresses":[]},
        "fields":[],"bearer":"synthetic"});
    assert!(serde_json::from_value::<Registration>(inline).is_err());
    assert!(
        transport::bearer_header("synthetic")
            .unwrap()
            .is_sensitive()
    );
    assert!(transport::bearer_header("").is_none());
}
#[test]
fn exact_dns_set_and_scope_or_nothing() {
    let r = policy();
    let addr = SocketAddr::from(([10, 20, 30, 40], 8443));
    let changed = SocketAddr::from(([10, 20, 30, 41], 8443));
    let public = IpAddr::V4(Ipv4Addr::new(23, 42, 51, 68));
    let external = SocketAddr::new(public, 8443);
    assert_eq!(r.network.resolve(8443, [addr].into_iter()), Some(addr));
    for list in [
        vec![],
        vec![changed],
        vec![addr, external],
        vec![addr, changed],
        vec![external],
    ] {
        assert!(r.network.resolve(8443, list.into_iter()).is_none());
    }
    let net = Network::Public {
        addresses: vec![public],
    };
    assert_eq!(net.resolve(8443, [external].into_iter()), Some(external));
    assert!(net.resolve(8443, [external, addr].into_iter()).is_none());
    assert!(net.resolve(443, [external].into_iter()).is_none());
    assert!(
        Network::Public {
            addresses: vec![addr.ip()]
        }
        .approved()
        .is_none()
    );
}
#[test]
fn infrastructure_is_never_approved() {
    for ip in [
        "0.0.0.0",
        "127.0.0.1",
        "169.254.1.1",
        "168.63.129.16",
        "100.100.100.200",
        "192.0.2.1",
        "192.31.196.1",
        "192.52.193.1",
        "192.88.99.1",
        "192.175.48.1",
        "198.18.1.1",
        "224.0.0.1",
        "::",
        "::1",
        "fe80::1",
        "ff02::1",
        "fd00:ec2::1",
        "fd00:ec2::254",
        "2001:db8::1",
        "64:ff9b::1",
        "::ffff:10.20.30.40",
        "::ffff:168.63.129.16",
    ] {
        let address = ip.parse().unwrap();
        assert!(
            Network::Public {
                addresses: vec![address]
            }
            .approved()
            .is_none()
        );
        assert!(
            Network::Private {
                address,
                leaf_sha256: digest(b"synthetic"),
                ca_der_hex: None
            }
            .approved()
            .is_none()
        );
        // Every non-public address refused by the shared classifier must also stay refused here.
        assert!(!duduclaw_core::net_addr::is_public_ip(&address), "{ip}");
    }
}

#[test]
fn endpoint_preflights_private_ca_der_hex_fail_closed() {
    for bad_ca in ["", "not-valid-hex", "deadbeef"] {
        let mut r = policy();
        r.network = Network::Private {
            address: IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40)),
            leaf_sha256: digest(b"synthetic"),
            ca_der_hex: Some(bad_ca.into()),
        };
        assert!(
            r.endpoint().is_none(),
            "invalid ca_der_hex {bad_ca:?} must fail endpoint preflight"
        );
    }
}
#[test]
fn fixed_https_only_and_per_destination_secrets() {
    let mut r = policy();
    let u = r.endpoint().unwrap();
    assert!(r.network.leaf_allowed(b"synthetic"));
    assert!(!r.network.leaf_allowed(b"different"));
    let a = r.request(&u, vec![]).unwrap();
    assert_eq!(a.method(), "POST");
    assert_eq!(a.uri(), "/events");
    assert_eq!(a.headers()["host"], "inventory.example.invalid:8443");
    assert!(!a.headers().contains_key("authorization"));
    assert!(
        !policy()
            .request(&u, vec![])
            .unwrap()
            .headers()
            .contains_key("authorization")
    );
    for url in [
        "http://inventory.example.invalid/",
        "https://inventory.example.invalid/?q",
        "https://inventory.example.invalid/#x",
        "https://user@inventory.example.invalid/",
        "https://localhost/",
        "https://metadata.google.internal/",
        "https://127.0.0.1/",
    ] {
        r.url = url.into();
        assert!(r.endpoint().is_none());
    }
}
#[test]
fn receipts_are_bounded_and_distinguish_preflight_from_ambiguity() {
    assert_eq!(Delivery::NotSent.receipt(), "webhook_not_sent");
    assert_eq!(Delivery::Unknown(None).receipt(), "webhook_unknown");
    assert_eq!(
        Delivery::Unknown(Some(307)).receipt(),
        "webhook_unknown_http_307"
    );
    assert_eq!(
        Delivery::Accepted(204).receipt(),
        "webhook_accepted_http_204"
    );
}

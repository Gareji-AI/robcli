use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

/// Port 1 on loopback is closed: a regression must not reach a developer's resident Chrome.
const CLOSED_CDP: &str = "http://127.0.0.1:1";

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rob"))
        .env("ROBCLI_CDP", CLOSED_CDP)
        .args(args)
        // Even a regression must not discover the developer's real browser.
        .env("APPDATA", root)
        .env("LOCALAPPDATA", root)
        .env("HOME", root)
        .env("XDG_STATE_HOME", root)
        .output()
        .unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn help_version_and_schema_do_not_read_browser_or_create_state() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["--help"][..],
        &["--version"],
        &["experiences", "list", "--help"],
        &["schema", "--json"],
    ] {
        let output = run(root.path(), args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let schema = json(&run(root.path(), &["schema"]));
    assert_eq!(schema["data"]["project"], "robcli");
    assert_eq!(schema["data"]["safety"]["offlineByDefault"], true);
    assert_eq!(schema["data"]["safety"]["maximumRequestsPerRun"], 5);
    assert_eq!(schema["data"]["safety"]["minimumRequestIntervalMs"], 2000);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn all_account_commands_are_offline_unless_live_is_explicit() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["whoami"][..],
        &["auth", "check"],
        &["experiences", "list", "--all"],
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn group_listing_is_available_but_offline_without_explicit_permission() {
    let root = tempfile::tempdir().unwrap();
    let output = run(root.path(), &["groups", "list"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn public_discovery_commands_aliases_and_schema_work_offline_without_firefox() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["charts", "sorts"][..],
        &["charts", "games"],
        &["charts", "music"],
        &["games", "get", "--universe", "77"],
        &["places", "get", "--place", "88"],
        &["games", "music", "--universe", "77"],
        &["games", "passes", "--universe", "77"],
        &["games", "products", "--place", "88"],
    ] {
        let out = run(root.path(), args);
        assert_eq!(
            json(&out)["error"]["code"],
            "live_not_enabled",
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let schema = json(&run(root.path(), &["schema"]));
    assert_eq!(
        schema["data"]["publicDiscovery"]["placeAndUniverseIdsAreDistinct"],
        true
    );
    assert_eq!(schema["data"]["publicDiscovery"]["salesRevenue"], false);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn discovery_bad_input_and_profile_are_rejected_before_live_state_or_credentials() {
    let root = tempfile::tempdir().unwrap();
    for (args, code) in [
        (
            &["charts", "games", "--profile", "fake", "--live"][..],
            "discovery_anonymous_only",
        ),
        (
            &["charts", "games", "--sort", "bad/route", "--live"],
            "discovery_query_invalid",
        ),
        (
            &["charts", "sorts", "--country", "bad", "--live"],
            "discovery_query_invalid",
        ),
        (
            &[
                "games",
                "get",
                "--universe",
                "77",
                "--place",
                "88",
                "--live",
            ],
            "invalid_arguments",
        ),
        (
            &["games", "music", "--place", "0", "--live"],
            "invalid_arguments",
        ),
        (
            &[
                "games",
                "passes",
                "--universe",
                "77",
                "--limit",
                "31",
                "--live",
            ],
            "invalid_arguments",
        ),
    ] {
        let out = run(root.path(), args);
        assert_eq!(json(&out)["error"]["code"], code, "{args:?}");
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn all_discovery_reads_obey_shared_budget_without_browser_paths() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        state.join("traffic.json"),
        serde_json::to_vec(&serde_json::json!({"version":1,"starts":[now,now,now,now,now]}))
            .unwrap(),
    )
    .unwrap();
    for args in [
        &["charts", "games", "--live"][..],
        &["charts", "music", "--live"],
        &["games", "get", "--place", "88", "--live"],
        &["games", "music", "--universe", "77", "--live"],
        &["games", "passes", "--universe", "77", "--live"],
        &["games", "products", "--universe", "77", "--live"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rob"))
            .env("ROBCLI_CDP", CLOSED_CDP)
            .args(args)
            .env_remove("APPDATA")
            .env("LOCALAPPDATA", root.path())
            .env("HOME", root.path())
            .env("XDG_STATE_HOME", root.path())
            .output()
            .unwrap();
        assert_eq!(
            json(&out)["error"]["code"],
            "traffic_budget_exhausted",
            "{args:?}"
        );
        assert!(!state.join("live.lock").exists());
    }
}

#[test]
fn profiles_and_communities_are_anonymous_offline_by_default_and_links_are_local() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["users", "get", "--user", "77"][..],
        &["profile", "search", "--query", "Roblox"],
        &["users", "groups", "--user", "77"],
        &["users", "games", "--user", "77"],
        &["communities", "get", "--community", "42"],
        &["communities", "search", "--query", "Studio"],
        &["community", "roles", "--group", "42"],
        &["communities", "games", "--community", "42"],
    ] {
        let out = run(root.path(), args);
        assert_eq!(
            json(&out)["error"]["code"],
            "live_not_enabled",
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    let a = json(&run(root.path(), &["profiles", "link", "--user", "77"]));
    let b = json(&run(root.path(), &["community", "link", "--group", "42"]));
    assert_eq!(a["data"]["url"], "https://www.roblox.com/users/77/profile");
    assert_eq!(b["data"]["url"], "https://www.roblox.com/communities/42");
    assert_eq!(a["data"]["existsChecked"], false);
    assert_eq!(b["data"]["browserOpened"], false);
    let schema = json(&run(root.path(), &["schema"]));
    assert_eq!(schema["data"]["publicSocial"]["includePrivateRoles"], false);
    assert_eq!(schema["data"]["publicSocial"]["memberRosterHarvest"], false);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn social_profile_ids_page_sizes_and_keywords_fail_before_state_or_credentials() {
    let root = tempfile::tempdir().unwrap();
    for (args, code) in [
        (
            &[
                "users",
                "get",
                "--user",
                "77",
                "--profile",
                "fake",
                "--live",
            ][..],
            "social_anonymous_only",
        ),
        (
            &["communities", "get", "--community", "0", "--live"],
            "invalid_arguments",
        ),
        (
            &[
                "users", "search", "--query", "Roblox", "--limit", "11", "--live",
            ],
            "social_query_invalid",
        ),
        (
            &["communities", "search", "--query", "\n", "--live"],
            "social_query_invalid",
        ),
        (
            &[
                "communities",
                "roles",
                "--community",
                "42",
                "--limit",
                "26",
                "--live",
            ],
            "invalid_arguments",
        ),
        (
            &["communities", "join", "--community", "42", "--live"],
            "invalid_arguments",
        ),
    ] {
        let out = run(root.path(), args);
        assert_eq!(json(&out)["error"]["code"], code, "{args:?}");
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn public_people_and_community_reads_share_real_budget_without_firefox_discovery() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        state.join("traffic.json"),
        serde_json::to_vec(&serde_json::json!({"version":1,"starts":[now,now,now,now,now]}))
            .unwrap(),
    )
    .unwrap();
    for args in [
        &["users", "get", "--user", "77", "--live"][..],
        &["users", "communities", "--user", "77", "--live"],
        &["users", "games", "--user", "77", "--live"],
        &["users", "search", "--query", "Roblox", "--live"],
        &["communities", "get", "--community", "42", "--live"],
        &["communities", "roles", "--community", "42", "--live"],
        &["communities", "games", "--community", "42", "--live"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rob"))
            .env("ROBCLI_CDP", CLOSED_CDP)
            .args(args)
            .env_remove("APPDATA")
            .env("LOCALAPPDATA", root.path())
            .env("HOME", root.path())
            .env("XDG_STATE_HOME", root.path())
            .output()
            .unwrap();
        assert_eq!(
            json(&out)["error"]["code"],
            "traffic_budget_exhausted",
            "{args:?}"
        );
        assert!(!state.join("live.lock").exists());
    }
}

#[test]
fn creator_store_search_is_offline_by_default_and_marketplace_alias_is_discoverable() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &[
            "marketplace",
            "search",
            "--type",
            "audio",
            "--audio-type",
            "music",
            "--query",
            "ambient",
        ],
    );
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    let links = run(root.path(), &["store", "link", "--asset", "77"]);
    assert!(links.status.success());
    assert_eq!(
        json(&links)["data"]["storeUrl"],
        "https://create.roblox.com/store/asset/77"
    );
    assert_eq!(json(&links)["data"]["usagePermissionVerified"], false);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn avatar_catalog_is_offline_by_default_and_links_keep_asset_bundle_namespaces_separate() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &["avatar", "search", "--type", "jacket", "--query", "black"],
    );
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    let asset = run(root.path(), &["catalog", "link", "--asset", "77"]);
    let bundle = run(root.path(), &["avatar", "link", "--bundle", "77"]);
    assert!(asset.status.success());
    assert!(bundle.status.success());
    assert_eq!(
        json(&asset)["data"]["catalogUrl"],
        "https://www.roblox.com/catalog/77"
    );
    assert_eq!(
        json(&bundle)["data"]["catalogUrl"],
        "https://www.roblox.com/bundles/77"
    );
    assert_eq!(
        json(&bundle)["data"]["appearanceHint"]["canUseAsSingleAssetId"],
        false
    );
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn avatar_profile_price_and_ambiguous_id_inputs_stop_before_credentials() {
    let root = tempfile::tempdir().unwrap();
    let profile = run(
        root.path(),
        &[
            "avatar",
            "search",
            "--query",
            "black",
            "--profile",
            "fake",
            "--live",
        ],
    );
    assert_eq!(json(&profile)["error"]["code"], "avatar_anonymous_only");
    let price = run(
        root.path(),
        &[
            "avatar",
            "search",
            "--query",
            "black",
            "--min-price",
            "100",
            "--max-price",
            "10",
            "--live",
        ],
    );
    assert_eq!(json(&price)["error"]["code"], "avatar_query_invalid");
    let ambiguous = run(
        root.path(),
        &[
            "avatar", "link", "--asset", "77", "--bundle", "77", "--live",
        ],
    );
    assert_eq!(json(&ambiguous)["error"]["code"], "invalid_arguments");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn avatar_catalog_shares_budget_without_firefox_paths_or_identity_requests() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        state.join("traffic.json"),
        serde_json::to_vec(&serde_json::json!({"version":1,"starts":[now,now,now,now,now]}))
            .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rob"))
        .env("ROBCLI_CDP", CLOSED_CDP)
        .args(["avatar", "search", "--query", "black", "--live"])
        .env_remove("APPDATA")
        .env("LOCALAPPDATA", root.path())
        .env("HOME", root.path())
        .env("XDG_STATE_HOME", root.path())
        .output()
        .unwrap();
    assert_eq!(json(&output)["error"]["code"], "traffic_budget_exhausted");
    assert!(!state.join("live.lock").exists());
}

#[test]
fn store_invalid_audio_filters_and_profile_selection_are_rejected_before_credentials() {
    let root = tempfile::tempdir().unwrap();
    let invalid = run(
        root.path(),
        &[
            "store",
            "search",
            "--type",
            "model",
            "--query",
            "tree",
            "--audio-type",
            "music",
            "--live",
        ],
    );
    assert_eq!(json(&invalid)["error"]["code"], "store_search_invalid");
    let profile = run(
        root.path(),
        &[
            "store",
            "get",
            "--asset",
            "77",
            "--profile",
            "not-a-browser",
            "--live",
        ],
    );
    assert_eq!(json(&profile)["error"]["code"], "store_anonymous_only");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn public_store_uses_the_shared_budget_without_a_firefox_directory_or_appdata() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::fs::write(
        state.join("traffic.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "starts": [now,now,now,now,now] }))
            .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rob"))
        .env("ROBCLI_CDP", CLOSED_CDP)
        .args([
            "store", "search", "--type", "audio", "--query", "ambient", "--live",
        ])
        .env_remove("APPDATA")
        .env("LOCALAPPDATA", root.path())
        .env("HOME", root.path())
        .env("XDG_STATE_HOME", root.path())
        .output()
        .unwrap();
    assert_eq!(json(&output)["error"]["code"], "traffic_budget_exhausted");
    assert!(!state.join("live.lock").exists());
}

#[test]
fn key_creation_defaults_to_an_offline_plan_without_secret_or_browser_access() {
    let root = tempfile::tempdir().unwrap();
    let expiry = chrono::DateTime::<chrono::Utc>::from_timestamp(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 86400,
        0,
    )
    .unwrap()
    .to_rfc3339();
    let request = root.path().join("key-plan.json");
    std::fs::write(&request, serde_json::to_vec(&serde_json::json!({
        "name": "analytics-read", "expirationTime": expiry, "allowedCidrs": ["203.0.113.7/32"],
        "scopes": [{ "scopeType": "universe-analytics", "targetParts": ["777"], "operations": ["universe.analytics:read"] }]
    })).unwrap()).unwrap();
    let output = run(
        root.path(),
        &[
            "apikey",
            "create",
            "--request",
            request.to_str().unwrap(),
            "--secret-name",
            "analytics-read",
        ],
    );
    assert!(output.status.success());
    assert_eq!(json(&output)["data"]["dryRun"], true);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn analytics_csv_export_is_offline_and_does_not_start_a_browser_by_default() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention?groupId=42",
            "--chart",
            "Day 1 retention",
            "--output",
            root.path().join("retention.csv").to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn browser_page_loading_needs_separate_consent_before_any_credential_access() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention?annotation=Benchmark",
            "--chart",
            "Day 1 retention",
            "--output",
            root.path().join("out.csv").to_str().unwrap(),
            "--live",
        ],
    );
    assert_eq!(
        json(&output)["error"]["code"],
        "browser_navigation_not_allowed"
    );
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn interactive_login_still_requires_live_before_reading_credentials_or_opening_firefox() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention",
            "--chart",
            "Day 1 retention",
            "--output",
            root.path().join("out.csv").to_str().unwrap(),
            "--interactive-login",
            "--group",
            "42",
        ],
    );
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn contradictory_analytics_owner_is_rejected_before_browser_credentials() {
    let root = tempfile::tempdir().unwrap();
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention?groupId=42",
            "--chart",
            "Day 1 retention",
            "--output",
            root.path().join("out.csv").to_str().unwrap(),
            "--group",
            "43",
            "--live",
        ],
    );
    assert_eq!(json(&output)["error"]["code"], "analytics_owner_conflict");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn settings_group_switch_and_dashboard_links_have_explicit_targets() {
    let root = tempfile::tempdir().unwrap();
    let settings = run(
        root.path(),
        &[
            "experiences",
            "settings",
            "--universe",
            "77",
            "--group",
            "42",
        ],
    );
    assert_eq!(json(&settings)["error"]["code"], "live_not_enabled");
    let group = run(root.path(), &["experiences", "list", "--group", "42"]);
    assert_eq!(json(&group)["error"]["code"], "live_not_enabled");
    let links = run(
        root.path(),
        &["dashboard", "links", "--universe", "77", "--group", "42"],
    );
    assert!(links.status.success());
    assert_eq!(
        json(&links)["data"]["settingsUrl"],
        "https://create.roblox.com/dashboard/creations/experiences/77/configure?groupId=42"
    );
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn unsupported_writes_keys_and_cookie_arguments_do_not_echo_values() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["publish", "--live"][..],
        &["--api-key", "synthetic-do-not-echo", "whoami"],
        &["--cookie", "synthetic-do-not-echo", "whoami"],
        &["experiences", "list", "--limit", "synthetic-do-not-echo"],
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(64));
        assert_eq!(json(&output)["error"]["code"], "invalid_arguments");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-do-not-echo"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic-do-not-echo"));
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn live_with_a_fake_profile_root_stops_before_transport() {
    let root = tempfile::tempdir().unwrap();
    let output = run(root.path(), &["whoami", "--live"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "firefox_profile_ambiguous");
    for entry in walk(root.path()) {
        assert_ne!(entry.file_name().unwrap(), "traffic.json");
        assert_ne!(entry.file_name().unwrap(), "live.lock");
    }
}

#[test]
fn public_commands_reject_a_browser_selection_before_state_or_credentials() {
    let root = tempfile::tempdir().unwrap();
    for (args, code) in [
        (
            &[
                "store",
                "get",
                "--asset",
                "77",
                "--browser",
                "chrome",
                "--live",
            ][..],
            "store_anonymous_only",
        ),
        (
            &["charts", "games", "--browser", "firefox", "--live"],
            "discovery_anonymous_only",
        ),
        (
            &[
                "avatar",
                "search",
                "--query",
                "black",
                "--browser",
                "auto",
                "--live",
            ],
            "avatar_anonymous_only",
        ),
        (
            &[
                "users",
                "get",
                "--user",
                "77",
                "--browser",
                "chrome",
                "--live",
            ],
            "social_anonymous_only",
        ),
        (
            &["plan", "--", "charts", "games", "--browser", "chrome"],
            "plan_anonymous_only",
        ),
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(json(&output)["error"]["code"], code, "{args:?}");
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn chrome_with_a_firefox_profile_conflicts_before_live_or_state() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["whoami", "--browser", "chrome", "--profile", "main"][..],
        &[
            "groups",
            "list",
            "--browser",
            "chrome",
            "--profile",
            "main",
            "--live",
        ],
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(
            json(&output)["error"]["code"],
            "browser_profile_conflict",
            "{args:?}"
        );
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn unreachable_chrome_stops_chrome_and_auto_moves_on_to_firefox() {
    let root = tempfile::tempdir().unwrap();
    let chrome = run(root.path(), &["whoami", "--browser", "chrome", "--live"]);
    assert_eq!(chrome.status.code(), Some(2));
    assert_eq!(json(&chrome)["error"]["code"], "chrome_unavailable");
    // Nothing listens on CLOSED_CDP: auto reaches Firefox under the fake APPDATA/HOME.
    let auto = run(root.path(), &["whoami", "--browser", "auto", "--live"]);
    assert_eq!(json(&auto)["error"]["code"], "firefox_profile_ambiguous");
    let open = run(root.path(), &["auth", "open", "--live"]);
    assert_eq!(json(&open)["command"], "auth open");
    assert_eq!(json(&open)["error"]["code"], "chrome_unavailable");
    for entry in walk(root.path()) {
        assert_ne!(entry.file_name().unwrap(), "traffic.json");
        assert_ne!(entry.file_name().unwrap(), "live.lock");
    }
    let plan = json(&run(
        root.path(),
        &["plan", "--", "whoami", "--browser", "chrome"],
    ));
    assert_eq!(plan["ok"], true);
}

#[test]
fn auth_open_is_live_gated_chrome_only_and_reads_nothing() {
    let root = tempfile::tempdir().unwrap();
    let offline = run(root.path(), &["auth", "open"]);
    assert_eq!(json(&offline)["error"]["code"], "live_not_enabled");
    for args in [
        &["auth", "open", "--browser", "firefox", "--live"][..],
        &["auth", "open", "--profile", "main", "--live"],
    ] {
        let output = run(root.path(), args);
        assert_eq!(
            json(&output)["error"]["code"],
            "auth_open_chrome_only",
            "{args:?}"
        );
    }
    let invalid = Command::new(env!("CARGO_BIN_EXE_rob"))
        .args(["auth", "open", "--live"])
        .env("ROBCLI_CDP", "http://10.0.0.5:9223")
        .env("APPDATA", root.path())
        .env("LOCALAPPDATA", root.path())
        .env("HOME", root.path())
        .env("XDG_STATE_HOME", root.path())
        .output()
        .unwrap();
    assert_eq!(json(&invalid)["error"]["code"], "chrome_endpoint_invalid");
    let plan = json(&run(root.path(), &["plan", "--", "auth", "open"]));
    assert_eq!(plan["ok"], true);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn parse_failures_keep_the_invoked_command_and_failure_class_without_echoing_values() {
    let root = tempfile::tempdir().unwrap();
    // (argv, expected command label, expected detail)
    for (args, command, detail) in [
        (
            &["store", "search"][..],
            "store search",
            "missing required argument",
        ),
        (&["games", "get"], "games get", "missing required argument"),
        (
            &["gamse", "get", "--universe-id", "1"],
            "parse",
            "invalid subcommand",
        ),
        (
            &["games", "get", "--universe", "1", "--nope"],
            "games get",
            "unknown argument",
        ),
        (
            &["charts", "games", "--sort", "a", "--sort", "b"],
            "charts games",
            "conflicting arguments",
        ),
        (
            &["experiences", "list", "--limit", "999"],
            "experiences list",
            "invalid value",
        ),
        (
            &["users", "get", "--user", "abc"],
            "users get",
            "invalid value",
        ),
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        let value = json(&output);
        assert_eq!(value["command"], command, "{args:?}");
        assert_eq!(value["error"]["code"], "invalid_arguments", "{args:?}");
        assert_eq!(value["error"]["details"]["detail"], detail, "{args:?}");
        // The five original repros are now distinguishable.
        assert!(!String::from_utf8_lossy(&output.stdout).contains("argv"));
    }
    // A supplied value is never echoed, including through a global option.
    for args in [
        &["--profile", "synthetic-secret-profile", "games", "get"][..],
        &["--browser", "chrome", "games", "get"],
        &["users", "get", "--user", "synthetic-secret-value"],
        &["gamse", "get", "synthetic-secret-value"],
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        let rendered = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(
            !rendered.contains("synthetic-secret"),
            "{args:?}: {rendered}"
        );
    }
    // The plan wrapper keeps its own no-execution refusal.
    let wrapped = run(root.path(), &["plan", "--", "gamse", "get"]);
    assert_eq!(wrapped.status.code(), Some(64));
    assert_eq!(json(&wrapped)["error"]["code"], "invalid_arguments");
}

#[test]
fn schema_advertises_the_shipped_creation_filter_badge_page_and_intel_archive() {
    let root = tempfile::tempdir().unwrap();
    let schema = json(&run(root.path(), &["schema"]));
    let data = &schema["data"];
    // The published accessFilter is an int32 enum; `Public` is not a wire value.
    assert_eq!(
        data["publicSocial"]["creationAccessFilter"]["wireValue"],
        "2"
    );
    assert_eq!(data["publicSocial"]["creationAccessFilter"]["public"], 2);
    // Badge pages differ from the 30-item chart/music/pass/product families.
    assert_eq!(data["publicDiscovery"]["maximumOutputPageSize"], 30);
    assert_eq!(
        data["publicDiscovery"]["badgePageSizes"],
        serde_json::json!([10, 25, 50, 100])
    );
    assert_eq!(
        data["publicDiscovery"]["maximumOutputPageSizeByCommand"]["games badges"],
        100
    );
    assert_eq!(
        data["publicDiscovery"]["maximumOutputPageSizeByCommand"]["charts games"],
        30
    );
    // Every approved release target, including the Intel macOS archive.
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        data["releaseArchives"]["macosX86_64"],
        format!("robcli-{version}-macos-x86_64.tar.gz")
    );
    for key in [
        "windowsX86_64",
        "linuxX86_64",
        "macosAarch64",
        "macosX86_64",
    ] {
        assert!(
            data["releaseArchives"][key].is_string(),
            "{key} must be advertised"
        );
    }
    // The badge limit the schema advertises is the one the command accepts.
    for limit in ["10", "25", "50", "100"] {
        let planned = run(
            root.path(),
            &[
                "plan",
                "--",
                "games",
                "badges",
                "--universe",
                "77",
                "--limit",
                limit,
            ],
        );
        assert_eq!(json(&planned)["ok"], true, "{limit}");
    }
    let rejected = run(
        root.path(),
        &[
            "plan",
            "--",
            "games",
            "badges",
            "--universe",
            "77",
            "--limit",
            "30",
        ],
    );
    assert_ne!(json(&rejected)["ok"], true);
}

#[test]
fn analytics_plan_counts_the_seed_navigation_before_any_browser_work() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention";
    let output = root.path().join("out.csv");
    let output = output.to_str().unwrap();
    let planned = run(
        root.path(),
        &[
            "plan",
            "--",
            "analytics",
            "export",
            "--url",
            url,
            "--chart",
            "Day 1 retention",
            "--output",
            output,
        ],
    );
    let data = json(&planned);
    assert_eq!(data["ok"], true);
    assert_eq!(data["data"]["browserPageLoads"], 2);
    assert_eq!(data["data"]["csvClicks"], 1);
    assert_eq!(data["data"]["maximumDirectApiAttempts"], 2);
    assert_eq!(data["data"]["maximumSharedReservations"], 5);
    assert_eq!(data["data"]["trafficLockCreated"], false);
    assert!(!root.path().join("out.csv").exists());
    // A whitespace-only chart title fails the same offline preflight.
    let blank = run(
        root.path(),
        &[
            "plan",
            "--",
            "analytics",
            "export",
            "--url",
            url,
            "--chart",
            "   ",
            "--output",
            output,
        ],
    );
    assert_eq!(json(&blank)["error"]["code"], "analytics_url_invalid");
    assert!(!root.path().join("out.csv").exists());
}

#[test]
fn a_whitespace_chart_title_and_unreservable_csv_fail_before_credentials() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention";
    let blank = run(
        root.path(),
        &[
            "--live",
            "analytics",
            "export",
            "--url",
            url,
            "--chart",
            "   ",
            "--output",
            "out.csv",
            "--allow-browser-page-load",
        ],
    );
    assert_eq!(blank.status.code(), Some(2));
    assert_eq!(json(&blank)["error"]["code"], "analytics_url_invalid");
    // A missing parent directory is a local failure, reported before traffic
    // state or Firefox discovery created anything.
    let unreservable = run(
        root.path(),
        &[
            "--live",
            "analytics",
            "export",
            "--url",
            url,
            "--chart",
            "Day 1 retention",
            "--output",
            "missing-parent/out.csv",
            "--allow-browser-page-load",
        ],
    );
    let value = json(&unreservable);
    assert_eq!(value["error"]["code"], "csv_output_unavailable");
    assert!(!root.path().join("traffic.json").exists());
    assert!(!root.path().join("missing-parent/out.csv").exists());
}

fn state_root(root: &Path) -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    {
        root.join("robcli/traffic")
    }
    #[cfg(target_os = "macos")]
    {
        root.join("Library/Application Support/robcli/traffic")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        root.join("robcli/traffic")
    }
}

#[test]
fn another_process_cannot_replace_an_existing_live_lock() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let lock_path = state.join("live.lock");
    std::fs::write(&lock_path, "existing-owner-sentinel").unwrap();
    let held = std::fs::File::open(&lock_path).unwrap();
    let output = run(root.path(), &["whoami", "--live"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "live_probe_busy");
    assert_eq!(
        std::fs::read_to_string(&lock_path).unwrap(),
        "existing-owner-sentinel"
    );
    assert!(!state.join("traffic.json").exists());
    drop(held);
}

#[test]
fn a_new_process_cannot_bypass_the_shared_minute_budget() {
    let root = tempfile::tempdir().unwrap();
    let state = state_root(root.path());
    std::fs::create_dir_all(&state).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let original = serde_json::to_vec(
        &serde_json::json!({ "version": 1, "starts": [now, now, now, now, now] }),
    )
    .unwrap();
    std::fs::write(state.join("traffic.json"), &original).unwrap();
    let output = run(root.path(), &["whoami", "--live"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "traffic_budget_exhausted");
    assert_eq!(std::fs::read(state.join("traffic.json")).unwrap(), original);
    assert!(!state.join("live.lock").exists());
}

#[test]
fn environment_api_keys_and_raw_cookie_values_are_not_authentication_sources() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rob"))
        .env("ROBCLI_CDP", CLOSED_CDP)
        .args(["whoami", "--live"])
        .env("APPDATA", root.path())
        .env("LOCALAPPDATA", root.path())
        .env("HOME", root.path())
        .env("XDG_STATE_HOME", root.path())
        .env("RBXOC_API_KEY", "synthetic-do-not-echo")
        .env("RBX_API_KEY", "synthetic-do-not-echo")
        .env("RBX_COOKIE", "synthetic-do-not-echo")
        .env("ROBLOSECURITY", "synthetic-do-not-echo")
        .output()
        .unwrap();
    assert_eq!(json(&output)["error"]["code"], "firefox_profile_ambiguous");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-do-not-echo"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic-do-not-echo"));
}

#[test]
fn closed_stdout_is_exit_1_for_success_runtime_and_parser_errors() {
    for args in [&["schema"][..], &["whoami"], &["--definitely-invalid"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = Command::new(env!("CARGO_BIN_EXE_rob"))
            .env("ROBCLI_CDP", CLOSED_CDP)
            .args(args)
            .stdout(writer)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(1), "{args:?}");
    }
}

#[test]
fn dashboard_ids_use_the_signed_64_bit_contract_without_echoing_rejected_values() {
    let root = tempfile::tempdir().unwrap();
    let max = "9223372036854775807";
    let over = "9223372036854775808";
    let huge = "18446744073709551615";
    let accepted = run(
        root.path(),
        &["dashboard", "links", "--universe", max, "--group", max],
    );
    assert_eq!(accepted.status.code(), Some(0));
    assert_eq!(json(&accepted)["ok"], true);
    for args in [
        &["dashboard", "links", "--universe", over][..],
        &["dashboard", "links", "--universe", huge],
        &["dashboard", "links", "--universe", "77", "--group", huge],
        &["experiences", "settings", "--universe", huge],
        &["experiences", "list", "--group", over],
        &["apikey", "list", "--group", huge],
        &[
            "apikey",
            "create",
            "--request",
            "request.json",
            "--secret-name",
            "example",
            "--confirm-user",
            huge,
        ],
        &[
            "analytics",
            "export",
            "--url",
            "https://create.roblox.com/dashboard/creations/experiences/77/analytics/retention",
            "--chart",
            "Visits",
            "--output",
            "out.csv",
            "--group",
            huge,
        ],
    ] {
        let output = run(root.path(), args);
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        assert_eq!(json(&output)["error"]["code"], "invalid_arguments");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(!text.contains(over), "{args:?}");
        assert!(!text.contains(huge), "{args:?}");
    }
    let over_url = format!(
        "https://create.roblox.com/dashboard/creations/experiences/{huge}/analytics/retention"
    );
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            &over_url,
            "--chart",
            "Visits",
            "--output",
            "over.csv",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "analytics_url_invalid");
    assert!(!String::from_utf8_lossy(&output.stdout).contains(huge));
    let max_url = format!(
        "https://create.roblox.com/dashboard/creations/experiences/{max}/analytics/retention?groupId={max}"
    );
    let output = run(
        root.path(),
        &[
            "analytics",
            "export",
            "--url",
            &max_url,
            "--chart",
            "Visits",
            "--output",
            "max.csv",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(json(&output)["error"]["code"], "live_not_enabled");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn groups_list_schema_records_the_fixed_membership_query() {
    let root = tempfile::tempdir().unwrap();
    let schema = json(&run(root.path(), &["schema"]));
    assert_eq!(schema["data"]["groupsList"]["includeLocked"], false);
    assert_eq!(
        schema["data"]["groupsList"]["includeNotificationPreferences"],
        false
    );
    assert_eq!(schema["data"]["groupsList"]["discoveryType"], 0);
    assert_eq!(
        schema["data"]["groupsList"]["notificationPreferencesRequested"],
        false
    );
}

#[test]
fn doctor_plan_compare_and_new_reads_stay_offline() {
    let root = tempfile::tempdir().unwrap();
    let doctor = run(root.path(), &["doctor"]);
    assert_eq!(doctor.status.code(), Some(0));
    let report = json(&doctor);
    assert_eq!(report["ok"], true);
    assert_eq!(report["cliVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["data"]["cookieDatabaseOpened"], false);
    assert_eq!(report["data"]["trafficStateOpened"], false);
    assert_eq!(report["data"]["pathsReturned"], false);
    assert_eq!(report["data"]["publicReadsNeedFirefox"], false);
    let rendered = String::from_utf8_lossy(&doctor.stdout);
    assert!(!rendered.contains(root.path().to_str().unwrap()));

    let plan = run(root.path(), &["--live", "plan", "--", "whoami"]);
    assert_eq!(plan.status.code(), Some(0));
    assert_eq!(json(&plan)["data"]["executes"], false);
    assert_eq!(json(&plan)["data"]["trafficLockCreated"], false);
    assert_eq!(json(&plan)["data"]["liveFlagPresent"], true);
    assert_eq!(json(&plan)["data"]["maximumDirectApiAttempts"], 1);

    let leaked = run(root.path(), &["plan", "--", "--cookie", "secret-value"]);
    assert_eq!(leaked.status.code(), Some(64));
    assert!(!String::from_utf8_lossy(&leaked.stdout).contains("secret-value"));

    for args in [
        &["games", "icon", "--universe", "77"][..],
        &["games", "thumbnails", "--universe", "77"],
        &["games", "badges", "--universe", "77"],
        &["avatar", "bundle", "--bundle", "77"],
    ] {
        let output = run(root.path(), args);
        assert_eq!(
            json(&output)["error"]["code"],
            "live_not_enabled",
            "{args:?}"
        );
    }

    let before = root.path().join("before.json");
    let after = root.path().join("after.json");
    std::fs::write(&before, r#"{"ok":true,"command":"games get"}"#).unwrap();
    std::fs::write(&after, r#"{"ok":true,"command":"games get"}"#).unwrap();
    let compared = run(
        root.path(),
        &[
            "compare",
            "--before",
            before.to_str().unwrap(),
            "--after",
            after.to_str().unwrap(),
        ],
    );
    assert_eq!(
        json(&compared)["error"]["code"],
        "snapshot_metadata_missing"
    );
    let schema = json(&run(root.path(), &["schema"]));
    assert_eq!(schema["data"]["releaseArchives"]["signed"], false);
    assert_eq!(
        schema["data"]["releaseArchives"]["checksumIsPublisherIdentity"],
        false
    );
    assert!(
        !root.path().join("traffic.json").exists(),
        "offline commands must not create traffic state"
    );
}

fn walk(root: &Path) -> Vec<std::path::PathBuf> {
    let mut output = Vec::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            output.extend(walk(&path));
        }
        output.push(path);
    }
    output
}

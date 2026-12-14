use super::*;

/// The shipped catalogue with the fixture entries first, as unit tests see it.
fn with_fixtures(fixtures: &str, shipped: &str, key: &str) -> String {
    let mut merged: serde_json::Value = serde_json::from_str(shipped).unwrap();
    let mut rows: Vec<serde_json::Value> = serde_json::from_str::<serde_json::Value>(fixtures)
        .unwrap()[key]
        .as_array()
        .unwrap()
        .clone();
    rows.extend(merged[key].as_array().unwrap().iter().cloned());
    merged[key] = serde_json::Value::Array(rows);
    serde_json::to_string_pretty(&merged).unwrap()
}

pub(super) fn fixture_models() -> String {
    with_fixtures(FIXTURE_MODELS, MODELS, "models")
}

pub(super) fn fixture_profiles() -> String {
    with_fixtures(BENCH_PROFILES, PROFILES, "profiles")
}

#[test]
fn endpoint_profiles_trim_aliases_and_exclude_the_ct2_sidecar() {
    assert_eq!(
        endpoint_prompt_profile("  INDEX-TRANSLATE-2B:latest  ")
            .unwrap()
            .unwrap()
            .id,
        "index-translate-2b"
    );
    assert_eq!(
        prompt_profile("quickmt-ja-en-v2").unwrap().layout.server,
        RequestServer::Ctranslate2
    );
    assert!(endpoint_prompt_profile(" quickmt-ja-en-v2 ")
        .unwrap()
        .is_none());
    assert!(!endpoint_translation_only("quickmt-ja-en-v2").unwrap());
}

#[test]
fn quickmt_bundle_is_pinned_cpu_only_and_requires_licence_acceptance() {
    let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
    let profile = prompt_profile(&entry.prompt_profile).unwrap();
    assert_eq!(profile.layout.server, RequestServer::Ctranslate2);
    assert!(profile.translation_only);
    assert!(profile.supports("Japanese", "English"));
    assert!(!profile.supports("English", "Japanese"));
    assert!(!profile.supports("Japanese", "French"));
    assert_eq!(entry.files().count(), 7);
    assert_eq!(entry.download_bytes(), 211_308_756);
    assert_eq!(
        entry
            .placement_with(&Hardware::default(), true, || Ok("sidecar".into()))
            .0,
        Fit::Recommended
    );
    assert_eq!(entry.licence.id, "CC-BY-4.0");
    assert!(entry.licence.needs_acceptance());
    assert!(!entry.licence.accepted_in(&[]));
    assert!(entry
        .licence
        .accepted_in(&[entry.licence.acceptance("2026-12-02")]));
    let notice = entry.licence.notice();
    assert!(notice.contains("quickmt/quickmt-ja-en") && notice.contains("Yokii2"));
}

#[test]
fn quickmt_placement_requires_sidecar_and_cpu_memory() {
    let home = crate::runtime::tests::TestHome::new();
    let executable = home.path().join("sidecar");
    let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
    let check = || super::super::ct2::check_executable(executable.clone());
    let hardware = Hardware::preview("desktop");
    let (fit, _, reason) = entry.placement_with(&hardware, false, check);
    assert_eq!(fit, Fit::WontFit);
    assert!(reason.contains("rpgt-ct2") && reason.contains("beside"));
    std::fs::write(&executable, []).unwrap();
    let (fit, device, _) = entry.placement_with(&hardware, false, check);
    assert_eq!(fit, Fit::Recommended);
    assert!(device.gpu_index.is_none());
    let mut hardware = hardware;
    hardware.ram_bytes = Some(entry.minimum_ram_bytes - 1);
    let (fit, _, reason) = entry.placement_with(&hardware, false, check);
    assert_eq!(fit, Fit::WontFit);
    assert!(reason.contains("Needs") && reason.contains("RAM on CPU"));
}

#[test]
fn shipped_catalogue_has_only_release_models_and_their_profiles() {
    let shipped = Catalogue::parse(MODELS, PROFILES).unwrap();
    assert!(shipped.models.iter().all(|entry| !entry.fixture));
    let used: HashSet<_> = shipped
        .models
        .iter()
        .map(|entry| entry.prompt_profile.as_str())
        .collect();
    let listed: HashSet<_> = shipped.profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(used, listed);
    let bench = parse_prompt_profiles(BENCH_PROFILES).unwrap();
    let generic: HashSet<_> = shipped
        .generic_profiles
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert!(bench
        .iter()
        .all(|p| !listed.contains(p.id.as_str()) && !generic.contains(p.id.as_str())));
}
#[test]
fn shipped_request_defaults_are_validated_when_the_catalogue_loads() {
    assert!(Catalogue::parse(MODELS, PROFILES).is_ok());
    type Edit = fn(&mut serde_json::Value);
    let invalid: [(Edit, &str); 5] = [
        (
            |row| {
                row["templates"]
                    .as_object_mut()
                    .unwrap()
                    .remove("batch_loop_retry");
            },
            "batch_loop_retry",
        ),
        (
            |row| row["endpoint"]["server"] = "llama-cpp".into(),
            "endpoint server",
        ),
        (
            |row| row["endpoint"]["single_input"] = "translate-input".into(),
            "instructed-text",
        ),
        (
            |row| row["detect_max_tokens"] = 0.into(),
            "positive request limits",
        ),
        (
            |row| row["preflight_ping_temperature"] = (-0.2).into(),
            "non-negative temperatures",
        ),
    ];
    for (edit, expected) in invalid {
        let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
        edit(&mut profiles["defaults"]);
        let error = Catalogue::parse(MODELS, &profiles.to_string()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
    }
}

#[test]
fn full_and_minimal_profiles_require_instructed_single_input() {
    for instructions in ["full", "minimal"] {
        let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
        let profile = &mut profiles["profiles"][0];
        profile["layout"]["instructions"] = instructions.into();
        profile["layout"]["single_input"] = "translate-input".into();
        profile["layout"]["single_context"] = "none".into();
        let error = Catalogue::parse(MODELS, &profiles.to_string()).unwrap_err();
        assert!(error.to_string().contains("instructed-text"), "{error:#}");
    }
}

use crate::runtime::{DeviceKind, Gpu};

fn plamo_profile_with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Vec<PromptProfile>> {
    let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
    let list = profiles["profiles"].as_array_mut().unwrap();
    list.retain(|profile| profile["id"] == "plamo-3-translate-0-8b");
    edit(&mut list[0]);
    parse_prompt_profiles(&profiles.to_string())
}

#[test]
fn a_malformed_native_request_or_direction_is_rejected() {
    assert!(plamo_profile_with(|_| {}).is_ok());
    let rejected: [fn(&mut serde_json::Value); 10] = [
        |p| p["layout"]["input"] = "json-array".into(),
        |p| p["layout"]["server"] = "endpoint".into(),
        |p| p["layout"]["single_context"] = "user-block".into(),
        // A one-line text layout cannot carry a batch.
        |p| p["batch_strings"] = 4.into(),
        |p| p["request"]["model_card"] = "http://example.com".into(),
        |p| p["request"]["language_codes"] = serde_json::json!({}),
        |p| p["request"]["context_kwarg"] = "source_lang".into(),
        |p| p["directions"] = serde_json::json!([["japanese", "japanese"]]),
        |p| p["directions"] = serde_json::json!([["Japanese", "english"]]),
        // A direction needs a language code for each side.
        |p| p["directions"] = serde_json::json!([["korean", "english"]]),
    ];
    for edit in rejected {
        assert!(plamo_profile_with(edit).is_err());
    }
}

#[test]
fn character_exchange_templates_require_the_profiles_own_direction_and_native_layout() {
    let rejected: [fn(&mut serde_json::Value); 7] = [
        |p| p["character_exchange"]["he"]["source"] = "{target}".into(),
        |p| p["character_exchange"]["she"]["target"] = "{target} {target}".into(),
        |p| p["character_exchange"]["he"]["target"] = "{target} {extra}".into(),
        |p| p["character_exchange"]["he"]["target"] = "<|plamo:op|>{target}".into(),
        |p| p["character_exchange"]["direction"] = serde_json::json!(["english", "japanese"]),
        |p| p["directions"] = serde_json::json!([]),
        |p| p["translation_only"] = false.into(),
    ];
    for edit in rejected {
        assert!(plamo_profile_with(edit).is_err());
    }
    assert!(plamo_profile_with(|profile| {
        profile
            .as_object_mut()
            .unwrap()
            .remove("character_exchange");
    })
    .is_ok());
    let profiles = parse_prompt_profiles(PROFILES).unwrap();
    assert_eq!(
        profiles
            .iter()
            .filter(|p| p.character_exchange.is_some())
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["plamo-3-translate-0-8b", "plamo-3-translate-2b"],
    );
}

#[test]
fn every_pair_specific_profile_has_preflight_samples_for_its_sources() {
    let profiles = Catalogue::parse(MODELS, PROFILES).unwrap().profiles;
    assert!(profiles
        .iter()
        .any(|profile| !profile.directions.is_empty()));
    for profile in &profiles {
        for [from, _] in &profile.directions {
            assert!(
                super::pairs::preflight_samples(from).is_some(),
                "{} {from}",
                profile.id
            );
        }
    }
    for language in TESTED_LANGUAGES {
        let samples = super::pairs::preflight_samples(language).unwrap();
        assert_eq!(
            crate::codes::mask_codes(samples[1]).1.len(),
            2,
            "{language}"
        );
    }
}

#[test]
fn a_pair_specific_profile_refuses_other_pairs_by_name() {
    let profile = prompt_profile("plamo-3-translate-0-8b").unwrap();
    assert_eq!(profile.pairs_label(), "Japanese → English");
    assert!(profile.pair_refusal("Japanese", "English").is_none());
    let reversed = profile.pair_refusal("English", "Japanese").unwrap();
    assert!(
        reversed.contains("only Japanese → English, not English → Japanese"),
        "{reversed}"
    );
    let unset = profile.pair_refusal("", "English").unwrap();
    assert!(
        unset.contains("source language is not set") && !unset.contains(" →  "),
        "{unset}"
    );
    let any = prompt_profile("index-translate-2b").unwrap();
    assert!(any.pair_refusal("English", "Japanese").is_none());
    assert!(any.pair_refusal("", "English").is_none());
    // Any pair, but only of the languages its request can name.
    let named = prompt_profile("hunyuan-hy-mt3-1-8b").unwrap();
    assert!(named.pair_refusal("Korean", "German").is_none());
    // The check before Translate then picks samples in another language.
    assert!(!named.supports("English", "English"));
    assert!(named
        .pair_refusal("Japanese", "Swedish")
        .unwrap()
        .contains("does not translate Japanese → Swedish"));
}

#[test]
fn a_licence_with_terms_is_accepted_once_per_terms_and_link() {
    let plamo = &crate::runtime::catalogue_model("plamo-3-translate-0-8b")
        .unwrap()
        .licence;
    let notice = plamo.notice();
    assert!(
        notice.starts_with("Licence: PLaMo Community License · "),
        "{notice}"
    );
    assert!(notice.ends_with(plamo.url.as_deref().unwrap()));
    assert!(plamo.needs_acceptance());
    assert!(!plamo.accepted_in(&[]));
    let record = plamo.acceptance("2026-12-01");
    assert!(plamo.accepted_in(std::slice::from_ref(&record)));
    // The two PLaMo sizes share one licence: accepting it covers both.
    let other = &crate::runtime::catalogue_model("plamo-3-translate-2b")
        .unwrap()
        .licence;
    assert!(other.accepted_in(std::slice::from_ref(&record)));
    let changed = LicenceAcceptance {
        terms: Some("other terms".into()),
        ..record.clone()
    };
    assert!(!plamo.accepted_in(&[changed]));
    let saved: LicenceAcceptance =
        serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
    assert_eq!(saved, record);
    let permissive = &crate::runtime::catalogue_model("index-translate-2b")
        .unwrap()
        .licence;
    assert!(!permissive.needs_acceptance() && permissive.accepted_in(&[]));
    assert_eq!(permissive.notice(), format!("Licence: {}", permissive.id));
}

#[test]
fn licence_terms_and_link_are_validated() {
    let edited = |edit: fn(&mut serde_json::Value)| {
        let mut models: serde_json::Value = serde_json::from_str(MODELS).unwrap();
        let entry = models["models"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["id"] == "plamo-3-translate-0-8b")
            .unwrap();
        edit(&mut entry["licence"]);
        Catalogue::parse(&models.to_string(), PROFILES)
    };
    assert!(edited(|_| {}).is_ok());
    assert!(edited(|licence| licence["terms"] = "two\nlines".into()).is_err());
    assert!(edited(|licence| licence["url"] = "http://example.com/licence".into()).is_err());
}

#[test]
fn measured_concurrency_accepts_optional_host_ram_per_extra_slot() {
    let mut value = serde_json::json!({"kv_mib_per_slot": 192, "cuda_slots": [1, 2, 4]});
    let original: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
    assert!(original.valid());
    assert_eq!(original.host_ram_bytes_per_slot(), None);

    value["host_ram_mib_per_slot"] = serde_json::json!(108);
    let measured: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
    assert!(measured.valid());
    assert_eq!(measured.host_ram_bytes_per_slot(), Some(108 << 20));

    for invalid in [0, u64::MAX] {
        value["host_ram_mib_per_slot"] = serde_json::json!(invalid);
        let measured: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
        assert!(!measured.valid());
    }
}

#[test]
fn embedded_data_is_valid_and_fixture_stays_out_of_release_picker() {
    let data = catalogue().unwrap();
    let fixtures: Vec<_> = data.models.iter().filter(|entry| entry.fixture).collect();
    assert_eq!(fixtures.len(), 1);
    let fixture = fixtures[0];
    assert_eq!(fixture.id, "fixture-model");
    assert!(catalogue_models().unwrap().all(|entry| !entry.fixture));
    assert_eq!(
        prompt_profile(&fixture.prompt_profile)
            .unwrap()
            .output_constraint,
        OutputConstraint::ExactArray
    );
    assert!(prompt_profile("nonexistent-profile").is_err());
}

#[test]
fn catalogue_rejects_incomplete_pins_invalid_evidence_and_inconsistent_tiers() {
    for (from, to, reason) in [
        (
            "\"version\": 1",
            "\"version\": 2",
            "unsupported catalogue version",
        ),
        ("0123456789abcdef", "z123456789abcdef", "invalid download"),
        (
            "\"revision\": \"0123456789012345678901234567890123456789\"",
            "\"revision\": \"abcdef0\"",
            "invalid pinned revision",
        ),
        (
            "\"prompt_profile\": \"fixture-schema\"",
            "\"prompt_profile\": \"missing-profile\"",
            "unknown prompt profile",
        ),
        ("any-device", "high", "inconsistent tier"),
        (
            "\"format_pass_rate\": 1.0",
            "\"format_pass_rate\": 1.1",
            "invalid or duplicate benchmark evidence",
        ),
        (
            "\"context_length\": 4096",
            "\"context_length\": 2048",
            "exceeds the context length",
        ),
    ] {
        let models = fixture_models();
        let invalid = models.replacen(from, to, 1);
        assert_ne!(invalid, models);
        let result = Catalogue::parse(&invalid, &fixture_profiles());
        assert!(
            matches!(result, Err(error) if format!("{error:#}").contains(reason)),
            "{from}"
        );
    }
    let profiles = fixture_profiles().replace("\"batch_strings\": 2", "\"batch_strings\": 0");
    assert!(matches!(
        Catalogue::parse(&fixture_models(), &profiles),
        Err(error) if error.to_string().contains("invalid batch or context budget")
    ));
}

#[test]
fn every_release_model_has_evidence_for_every_tested_direction() {
    let count = TESTED_LANGUAGES.len();
    for entry in catalogue_models().unwrap() {
        let profile = prompt_profile(&entry.prompt_profile).unwrap();
        if !profile.directions.is_empty() {
            // A pair-specific model has evidence only for its own pairs.
            assert!(
                entry
                    .pair_evidence
                    .iter()
                    .all(|row| profile.supports(&row.source, &row.target)),
                "{}",
                entry.id
            );
            continue;
        }
        // Parsing already requires distinct, canonical, tested language pairs.
        assert_eq!(
            entry.pair_evidence.len(),
            count * (count - 1),
            "{}",
            entry.id
        );
    }
}

#[test]
fn pair_evidence_rejects_duplicate_directions_and_inconsistent_counts() {
    let mut models: serde_json::Value = serde_json::from_str(&fixture_models()).unwrap();
    let row = serde_json::json!({
        "host": "Synthetic GPU",
        "source": "japanese",
        "target": "english",
        "synthetic": {
            "strings": 30,
            "accepted": 28,
            "complete": 26,
            "code_checks": 30,
            "code_failures": 2,
            "chrf": 40.5,
            "lines_per_minute": 60.0
        }
    });
    models["models"][0]["pair_evidence"] = serde_json::json!([row]);
    assert!(Catalogue::parse(&models.to_string(), &fixture_profiles()).is_ok());
    models["models"][0]["pair_evidence"][0]["synthetic"]["complete"] = 29.into();
    assert!(Catalogue::parse(&models.to_string(), &fixture_profiles()).is_err());
    models["models"][0]["pair_evidence"] = serde_json::json!([row, row]);
    assert!(matches!(
        Catalogue::parse(&models.to_string(), &fixture_profiles()),
        Err(error) if error.to_string().contains("duplicate language-pair evidence")
    ));
}

#[test]
fn only_benchmark_profiles_may_disable_the_managed_constraint() {
    let models = fixture_models().replace("\"fixture\": true", "\"fixture\": false");
    let mut profiles: serde_json::Value = serde_json::from_str(&fixture_profiles()).unwrap();
    let fixture = profiles["profiles"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|profile| profile["id"] == "fixture-schema")
        .unwrap();
    fixture["output_constraint"] = serde_json::json!("none");
    let profiles = profiles.to_string();
    assert!(Catalogue::parse(&fixture_models(), &profiles).is_ok());
    assert!(matches!(
        Catalogue::parse(&models, &profiles),
        Err(error) if error.to_string().contains("requires an array or a native prompt profile")
    ));
}

#[test]
fn hardware_match_accounts_for_selected_backend_and_unknown_memory() {
    let entry = catalogue()
        .unwrap()
        .models
        .iter()
        .find(|entry| entry.fixture)
        .unwrap();
    let gpu_name = String::from("Fixture GPU");
    let gpu = Gpu {
        vendor: "Fixture".into(),
        name: gpu_name.clone(),
        kind: DeviceKind::Integrated,
        vram_bytes: Some(entry.recommended_vram_bytes),
        shared_vram_bytes: None,
        pci_bus: None,
        pci_ids: None,
        vulkan_uuid: None,
        cuda_uuid: None,
        vulkan_index: Some(0),
    };
    let mut hardware = Hardware {
        ram_bytes: Some(entry.minimum_ram_bytes),
        gpus: vec![gpu],
        ..Hardware::default()
    };
    let recommended = entry.match_hardware(&hardware, false);
    assert_eq!(recommended.fit, Fit::TightGpu);
    assert!(recommended.reason.contains(&gpu_name));

    let cpu = entry.match_hardware(&hardware, true);
    assert_eq!(cpu.fit, Fit::WillBeSlow);
    assert!(cpu.reason.contains("cpu_only"));
    hardware.gpus[0].vram_bytes = Some(entry.recommended_vram_bytes - 1);
    assert_eq!(entry.match_hardware(&hardware, false).fit, Fit::WillBeSlow);
    hardware.gpus[0].vram_bytes = None;
    assert!(entry
        .match_hardware(&hardware, false)
        .reason
        .contains("VRAM could not be verified"));
    hardware.ram_bytes = None;
    assert!(entry
        .match_hardware(&hardware, false)
        .reason
        .contains("RAM could not be verified"));
    hardware.ram_bytes = Some(entry.minimum_ram_bytes - 1);
    assert_eq!(entry.match_hardware(&hardware, false).fit, Fit::WontFit);

    let high = CatalogueEntry {
        tier: Tier::High,
        minimum_vram_bytes: entry.recommended_vram_bytes,
        ..Catalogue::parse(&fixture_models(), &fixture_profiles())
            .unwrap()
            .models
            .remove(0)
    };
    hardware.ram_bytes = Some(high.minimum_ram_bytes);
    hardware.gpus[0].vram_bytes = Some(high.minimum_vram_bytes - 1);
    assert_eq!(high.match_hardware(&hardware, false).fit, Fit::WillBeSlow);
    assert_eq!(high.match_hardware(&hardware, true).fit, Fit::WillBeSlow);
    hardware.ram_bytes = Some(high.minimum_ram_bytes - 1);
    assert_eq!(high.match_hardware(&hardware, false).fit, Fit::WontFit);
    hardware.gpus[0].vram_bytes = Some(high.minimum_vram_bytes);
    assert_eq!(high.match_hardware(&hardware, false).fit, Fit::TightGpu);
}

#[test]
fn qwen_profile_uses_the_measured_cap_and_cuda_width() {
    let profile = prompt_profile("qwen3-8-27b").unwrap();
    assert_eq!((profile.batch_strings, profile.batch_chars), (16, 3200));
    assert_eq!(profile.batch_output_multiplier, Some(4));
    let sizing = profile.concurrency.as_ref().unwrap();
    assert_eq!(sizing.cuda_slots, [1, 4]);
    assert_eq!(sizing.kv_mib_per_slot, 416);
    assert!(profile.no_context_shift);
}

use super::*;

fn vector(source: &str) -> DossierDraft {
    let mut value: Value = serde_json::from_str(source).unwrap();
    value.as_object_mut().unwrap().remove("schema_version");
    serde_json::from_value(value).unwrap()
}

fn v0() -> DossierDraft {
    vector(include_str!("vector-v0.json"))
}

#[test]
fn reproduces_both_canonical_vectors() {
    let redactor = Redactor::default();
    for (source, bytes, hash, cache_key) in [
        (
            include_str!("vector-v0.json"),
            963,
            "90d55e2d89634b4a21529c1218f98d0b8fd9ef280e9bc6916c24bd654adf2a72",
            "a0674e8b4126290f7220cf836032728dc119cb57198d3a17ce0a8c971e17c240",
        ),
        (
            include_str!("vector-v1.json"),
            1_314,
            "8b6b9d45bf9c2eccf99d4c5bd1f5680ee512a35cce86833278efa49ba7e1d560",
            "a0be09e215da267992cc5e50ec7362da8016c6054da890ff709a38cf549b7f4f",
        ),
    ] {
        let dossier =
            Dossier::build(vector(source), ServerEnvelope::default(), &redactor, None).unwrap();
        let expected = source.trim_end();
        assert_eq!(expected.len(), bytes);
        assert_eq!(dossier.canonical_payload(), expected);
        assert_eq!(dossier.dossier_hash(), hash);
        assert_eq!(
            dossier.cache_key(
                "identify-prompt-v1",
                "google/gemini-2.5-flash-lite",
                "identify-response-v1"
            ),
            cache_key
        );
        validate_payload(dossier.payload(), &redactor).unwrap();
    }
}

fn candidate(i: usize) -> Candidate {
    serde_json::from_value(json!({
        "key": format!("c{i}"),
        "origin": "pmd_search",
        "kind": "movie",
        "title": "A",
        "original_title": null,
        "aliases": [],
        "year": null,
        "runtime_minutes": null
    }))
    .unwrap()
}

fn neighbor(i: usize) -> KnownNeighbor {
    serde_json::from_value(json!({
        "relation": "sibling_folder_confirmed",
        "folder_name": format!("Movie {i}"),
        "title": "A",
        "year": null,
        "kind": "movie",
        "candidate_key": format!("c{i}"),
        "mapped_season_range": null,
        "source": "catalog_confirmed"
    }))
    .unwrap()
}

#[test]
fn redacts_recursively_before_hashing() {
    let mut draft = vector(include_str!("vector-v1.json"));
    draft.level = 2;
    draft.folder_context.sibling_folders = vec![
        "Access http://catalog.example.invalid/item?token=fake".into(),
        "machine-fixture".into(),
        "user@machine-fixture".into(),
    ];
    draft.known_neighbors = vec![neighbor(1)];
    draft.known_neighbors[0].title = "seen at 192.0.2.1".into();
    draft.subject.parsed.title_clean = "Cafe\u{301}\u{0}".into();
    draft.subject.parsed.release_group = Some("fixture@example.invalid".into());
    draft.candidates = vec![candidate(1)];
    draft.candidates[0].overview_short = Some("Notes: password=fixture-credential".into());
    draft.candidates[0].aliases = vec!["signed https://drive.example.invalid/item".into()];
    draft.probe.as_mut().unwrap().container_title = Some("Read /example/root/video".into());
    draft.subtitle_excerpt = Some(SubtitleExcerpt {
        origin: "embedded_stream".into(),
        language: None,
        window_s: [0, 3],
        chars: 0,
        text: "[example]\r\nfixture_mode = enabled".into(),
    });
    draft.deterministic_attempt.notes = vec!["Alpha\r\nBeta\x02".into()];
    let redactor = Redactor::with_hostnames(["machine-fixture"]);
    let dossier = Dossier::build(draft, ServerEnvelope::default(), &redactor, None).unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    assert_eq!(
        value["folder_context"]["sibling_folders"],
        json!(["[redacted]", "machine-fixture"])
    );
    assert_eq!(value["known_neighbors"][0]["title"], "[redacted]");
    assert_eq!(value["subject"]["parsed"]["title_clean"], "Café");
    assert_eq!(value["subject"]["parsed"]["release_group"], "[redacted]");
    assert_eq!(value["candidates"][0]["overview_short"], "[redacted]");
    assert_eq!(value["candidates"][0]["aliases"], json!(["[redacted]"]));
    assert!(value["probe"]["container_title"].is_null());
    assert_eq!(value["subtitle_excerpt"]["text"], "[redacted]");
    assert_eq!(value["subtitle_excerpt"]["chars"], 10);
    assert_eq!(
        value["deterministic_attempt"]["notes"],
        json!(["Alpha\nBeta"])
    );
    validate_payload(dossier.payload(), &redactor).unwrap();
}

#[test]
fn invalid_levels_and_references_are_refused() {
    let redactor = Redactor::default();
    let mut draft = v0();
    draft.level = 1;
    assert!(matches!(
        Dossier::build(draft, ServerEnvelope::default(), &redactor, None),
        Err(DossierError::Schema)
    ));

    let mut draft = v0();
    draft.candidates = vec![candidate(1), candidate(1)];
    assert!(matches!(
        Dossier::build(draft, ServerEnvelope::default(), &redactor, None),
        Err(DossierError::Reference)
    ));

    let mut draft = v0();
    draft.known_neighbors = vec![neighbor(1)];
    assert!(matches!(
        Dossier::build(draft, ServerEnvelope::default(), &redactor, None),
        Err(DossierError::Reference)
    ));
}

#[test]
fn over_budget_compression_keeps_priorities_and_remaps_internal_references() {
    let mut draft = v0();
    draft.deterministic_attempt.heuristic_leader_key = Some("c8".into());
    draft.known_neighbors = (2..=7).map(neighbor).collect();
    draft.candidates = (1..=8)
        .map(|i| {
            let mut candidate = candidate(i);
            candidate.overview_short = Some("🎞".repeat(400));
            candidate.aliases = (0..5).map(|n| format!("{n}{}", "🎞".repeat(255))).collect();
            candidate
        })
        .collect();
    draft.folder_context.file_sample = (0..30)
        .map(|i| format!("{i:02}{}", "🎞".repeat(300)))
        .collect();
    draft.scope = "folder".into();
    draft
        .folder_context
        .batch_files
        .extend((1..=10).map(|i| BatchFile {
            file_ref: format!("v{i}"),
            name: format!("{i}{}", "界".repeat(480)),
            release_key: "r0".into(),
        }));
    let reduced = (0..16).map(|i| format!("clip-{i}.mkv")).collect::<Vec<_>>();
    let envelope = ServerEnvelope {
        candidates: (1..=8)
            .map(|i| {
                (
                    format!("c{i}"),
                    vec![ExternalId::new("test", i.to_string())],
                )
            })
            .collect(),
        neighbors: vec![NeighborIdentity {
            candidate_key: Some("c8".into()),
            relative_path: "Folder/Clip.mkv".into(),
            external_ids: vec![],
        }],
        files: BTreeMap::new(),
    };

    let dossier = Dossier::build(draft, envelope, &Redactor::default(), Some(&reduced)).unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    assert_eq!(value["candidates"].as_array().unwrap().len(), 5);
    assert_eq!(value["deterministic_attempt"]["heuristic_leader_key"], "c5");
    assert_eq!(value["known_neighbors"][0]["candidate_key"], "c1");
    assert!(value["known_neighbors"][4]["candidate_key"].is_null());
    assert_eq!(dossier.envelope().candidates["c5"][0].value, "8");
    assert_eq!(
        dossier.envelope().neighbors[0].candidate_key.as_deref(),
        Some("c5")
    );
    assert_eq!(value["folder_context"]["file_sample"], json!(reduced));
    assert_eq!(
        value["candidates"][0]["overview_short"]
            .as_str()
            .unwrap()
            .len(),
        160
    );
    assert!(dossier.payload().len() <= MAX_DOSSIER_BYTES);
    validate_payload(dossier.payload(), &Redactor::default()).unwrap();
}

#[test]
fn rejects_a_document_still_over_the_utf8_limit() {
    let mut draft = v0();
    draft.scope = "folder".into();
    draft
        .folder_context
        .batch_files
        .extend((1..64).map(|i| BatchFile {
            file_ref: format!("v{i}"),
            name: "界".repeat(510),
            release_key: "r0".into(),
        }));
    assert!(matches!(
        Dossier::build(draft, ServerEnvelope::default(), &Redactor::default(), None),
        Err(DossierError::TooLarge { bytes }) if bytes > MAX_DOSSIER_BYTES
    ));
}

#[test]
fn level_zero_uses_existing_scan_sizes_and_fills_sample_after_overlap() {
    let draft = v0();
    let paths = (0..21)
        .map(|i| format!("Folder/Clip-{i:02}.mkv"))
        .collect::<Vec<_>>();
    let videos = paths
        .iter()
        .enumerate()
        .rev()
        .map(|(i, path)| ScanVideo {
            relative_path: path,
            size_bytes: if i == 0 || i == 15 { 20_000 } else { 10_000 },
            parsed: &draft.subject.parsed,
            release_key: "r0",
            release_label: "Release",
        })
        .collect::<Vec<_>>();
    let dossier = LevelZero {
        target_path: &paths[9],
        folder_videos: &videos,
        folder_scope: false,
        facet_hint: "movie".into(),
        sidecar_subtitles: vec![],
        sibling_folders: vec![],
        known_neighbors: vec![],
        deterministic_attempt: draft.deterministic_attempt,
        candidates: vec![],
        server_envelope: ServerEnvelope::default(),
    }
    .generate(&Redactor::default())
    .unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    let sample = value["folder_context"]["file_sample"].as_array().unwrap();
    assert_eq!(sample.len(), 16);
    assert_eq!(sample[6], "Clip-15.mkv");
    assert_eq!(sample[7], "Clip-17.mkv");
    assert_eq!(sample[11], "Clip-06.mkv");
    assert_eq!(
        value["folder_context"]["batch_files"][0]["name"],
        "Clip-09.mkv"
    );
    assert_eq!(dossier.envelope().files["v0"], paths[9]);
    assert!(value.get("probe").is_none());
}

#[test]
fn redaction_preserves_media_markers_and_protocol_tokens() {
    let mut draft = vector(include_str!("vector-v1.json"));
    draft.level = 2;
    draft.subject.parsed.release_group = Some("[SubsPlease]".into());
    draft.folder_context.sibling_folders = vec![
        "rtsp://stream.example.invalid/feed".into(),
        "Server [2001:db8::42]".into(),
    ];
    draft.candidates = vec![candidate(1)];
    draft.candidates[0].overview_short = Some("Starts at 01:23:45".into());
    draft.known_neighbors = vec![neighbor(1)];
    draft.subtitle_excerpt = Some(SubtitleExcerpt {
        origin: "embedded_stream".into(),
        language: None,
        window_s: [0, 3],
        chars: 0,
        text: "[Music]\n[Sighs]\n01:23:45\nAlice: Look.\nBob: I see it.".into(),
    });
    let redactor = Redactor::with_hostnames(["file", "movie", "c1", "r0"]);
    let dossier = Dossier::build(draft, ServerEnvelope::default(), &redactor, None).unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    assert_eq!(value["scope"], "file");
    assert_eq!(value["facet_hint"], "movie");
    assert_eq!(value["subject"]["parsed"]["release_group"], "[SubsPlease]");
    assert_eq!(
        value["folder_context"]["sibling_folders"],
        json!(["[redacted]"])
    );
    assert_eq!(
        value["folder_context"]["batch_files"][0]["release_key"],
        "r0"
    );
    assert_eq!(
        value["candidates"][0]["overview_short"],
        "Starts at 01:23:45"
    );
    assert_eq!(value["known_neighbors"][0]["candidate_key"], "c1");
    assert_eq!(
        value["subtitle_excerpt"]["text"],
        "[Music]\n[Sighs]\n01:23:45\nAlice: Look.\nBob: I see it."
    );
    validate_payload(dossier.payload(), &redactor).unwrap();
}

#[test]
fn file_references_use_numeric_order() {
    let mut draft = v0();
    draft.scope = "folder".into();
    draft
        .folder_context
        .batch_files
        .extend((1..=10).rev().map(|i| BatchFile {
            file_ref: format!("v{i}"),
            name: format!("Clip-{i}.mkv"),
            release_key: "r0".into(),
        }));
    let dossier =
        Dossier::build(draft, ServerEnvelope::default(), &Redactor::default(), None).unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    for (i, file) in value["folder_context"]["batch_files"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(file["file_ref"], format!("v{i}"));
    }
}

#[test]
fn rejects_explicit_null_excerpt_even_with_matching_hash() {
    let mut value: Value = serde_json::from_str(include_str!("vector-v1.json")).unwrap();
    value["level"] = json!(2);
    value["subtitle_excerpt"] = Value::Null;
    let hash = blake3::hash(canonical_json(&mut value).unwrap().as_bytes())
        .to_hex()
        .to_string();
    value["dossier_hash"] = json!(hash);
    let payload = canonical_json(&mut value).unwrap();
    assert!(matches!(
        validate_payload(&payload, &Redactor::default()),
        Err(DossierError::Schema)
    ));
}

#[test]
fn level_zero_limits_neighbors_and_clears_truncated_candidate_links() {
    let mut draft = v0();
    draft.deterministic_attempt.heuristic_leader_key = Some("c9".into());
    let videos = [ScanVideo {
        relative_path: "Folder/A.mkv",
        size_bytes: 1000,
        parsed: &draft.subject.parsed,
        release_key: "rtsp://stream.example.invalid/feed",
        release_label: "Release",
    }];
    let neighbors = (0..12)
        .rev()
        .map(|i| {
            let mut value = neighbor(1);
            value.folder_name = format!("Folder {i:02}");
            value.candidate_key = Some(if i % 2 == 0 { "c9" } else { "c1" }.into());
            value
        })
        .collect::<Vec<_>>();
    let envelope = ServerEnvelope {
        neighbors: neighbors
            .iter()
            .map(|n| NeighborIdentity {
                candidate_key: n.candidate_key.clone(),
                relative_path: n.folder_name.clone(),
                external_ids: vec![],
            })
            .collect(),
        ..ServerEnvelope::default()
    };
    let dossier = LevelZero {
        target_path: videos[0].relative_path,
        folder_videos: &videos,
        folder_scope: true,
        facet_hint: "movie".into(),
        sidecar_subtitles: vec![],
        sibling_folders: vec![],
        known_neighbors: neighbors,
        deterministic_attempt: draft.deterministic_attempt,
        candidates: (1..=9).map(|i| (candidate(i), vec![])).collect(),
        server_envelope: envelope,
    }
    .generate(&Redactor::default())
    .unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    assert_eq!(value["candidates"].as_array().unwrap().len(), 8);
    assert_eq!(value["known_neighbors"].as_array().unwrap().len(), 10);
    assert_eq!(dossier.envelope().neighbors.len(), 10);
    for (i, (neighbor, internal)) in value["known_neighbors"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&dossier.envelope().neighbors)
        .enumerate()
    {
        assert_eq!(neighbor["folder_name"], format!("Folder {i:02}"));
        assert_eq!(neighbor["folder_name"], internal.relative_path);
        assert_eq!(neighbor["candidate_key"], json!(internal.candidate_key));
        assert_eq!(
            internal.candidate_key.as_deref(),
            (i % 2 != 0).then_some("c1")
        );
    }
    assert!(value["deterministic_attempt"]["heuristic_leader_key"].is_null());
    assert_eq!(
        value["folder_context"]["batch_files"][0]["release_key"],
        "r0"
    );
    assert!(!dossier.payload().contains("rtsp:"));
}

#[test]
fn known_hostnames_only_redact_in_host_context() {
    let redactor = Redactor::with_hostnames(["apollo", "apollo.exemplo.invalid"]);
    for (text, expected) in [
        ("Apollo 13", "Apollo 13"),
        ("Apollo.mkv", "Apollo.mkv"),
        ("Apollo.srt", "Apollo.srt"),
        ("Apollo.1080p.WEB-DL", "Apollo.1080p.WEB-DL"),
        ("rtsp://apollo/feed", "[redacted]"),
        (r"\\apollo\share", "[redacted]"),
        ("operator@apollo", "[redacted]"),
        ("Apollo:443", "[redacted]"),
        ("apollo.example.invalid", "apollo.example.invalid"),
        ("Server apollo.exemplo.invalid", "[redacted]"),
        ("sub.apollo.exemplo.invalid", "sub.apollo.exemplo.invalid"),
        (
            "apollo.exemplo.invalid.other",
            "apollo.exemplo.invalid.other",
        ),
        ("/library/apollo/title.mkv", "[redacted]"),
    ] {
        let mut value = json!(text);
        redactor.apply(&mut value, "title");
        assert_eq!(value, expected, "{text}");
    }
}

#[test]
fn absent_candidate_metadata_is_omitted_even_during_compression() {
    let mut draft = v0();
    let mut entry = candidate(1);
    entry.title = "界".repeat(256);
    entry.aliases = (0..5).map(|i| format!("{i}{}", "界".repeat(255))).collect();
    draft.candidates = vec![entry];
    draft.folder_context.file_sample = (0..30)
        .map(|i| format!("{i}{}", "界".repeat(510)))
        .collect();
    let reduced = vec!["A.mkv".to_owned()];
    let redactor = Redactor::default();
    let dossier =
        Dossier::build(draft, ServerEnvelope::default(), &redactor, Some(&reduced)).unwrap();
    let value: Value = serde_json::from_str(dossier.payload()).unwrap();
    for key in [
        "overview_short",
        "original_language",
        "seasons_summary",
        "community_bridge",
        "episode_groups",
        "specials_window",
    ] {
        assert!(value["candidates"][0].get(key).is_none(), "{key}");
    }
    validate_payload(dossier.payload(), &redactor).unwrap();
}

#[test]
fn redacts_dotenv_filenames_at_path_and_text_boundaries() {
    for text in [
        ".env",
        "cat .env.local",
        "config/.env",
        ".env.production",
        ".env.prod.bak",
        "cat .env.prod.bak",
    ] {
        let mut value = json!(text);
        Redactor::default().apply(&mut value, "text");
        assert_eq!(value, "[redacted]", "{text}");
    }
}

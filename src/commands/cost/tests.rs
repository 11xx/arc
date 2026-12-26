use super::*;

/// A model share's estimate is the estimate tapes gives that share of a
/// usage answer, category by category: a Codex share whose cache reads
/// exceed its input leaves uncached input `undetermined` and nothing
/// else. Rejects pricing a share as the whole figure of its own
/// restatement, which also names that category a missing counter and an
/// unattributed part.
#[test]
fn a_share_estimate_carries_only_the_reasons_tapes_gives_the_share() {
    use agent_tapes_core::model::{TokenConvention, Tokens};
    use agent_tapes_core::pricing::{PriceTable, PricedFigure, RequestTerms};
    let table = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "cheap-model"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }
"#,
    )
    .unwrap();
    let convention = TokenConvention::of("codex").unwrap();
    let usage = agent_tapes_core::usage::ModelUsage {
        model: "cheap-model".to_string(),
        variant: None,
        tokens: Some(Tokens {
            input: Some(1_000_000),
            output: Some(0),
            reasoning: Some(0),
            cache_read: Some(2_000_000),
            cache_write: Some(0),
        }),
        cost: None,
        cost_coverage: None,
        request_count: None,
        measurement_coverage: BTreeMap::new(),
        measurement_incomplete: Vec::new(),
        measurement_completeness: MeasurementCompleteness::default(),
        list_price_estimate: None,
        cache_write_by_ttl: None,
    };
    let shares = std::slice::from_ref(&usage);
    let tapes = PricedFigure {
        disjoint: None,
        convention: Some(convention),
        model: None,
        selections: &[],
        observation: None,
        by_model: Some(shares),
        terms: RequestTerms {
            requests: None,
            billing: None,
            from: None,
            to: None,
        },
    }
    .estimate(&table)
    .by_model
    .remove(0)
    .expect("tapes prices the share");
    let [share] = &model_shares(
        shares,
        &MeasurementCompleteness::default(),
        convention,
        "codex",
    )[..] else {
        panic!("one share");
    };
    let disjoint = tapes_disjoint(&share.disjoint).unwrap();
    let arc = price_model(
        &disjoint,
        &share.model,
        None,
        false,
        &table,
        &CostRequestTerms::default(),
    )
    .finish()
    .expect("arc prices the share");
    assert_eq!(
        arc.measurement_completeness, tapes.measurement_completeness,
        "{tapes:#?}"
    );
    assert_eq!(arc.amount, tapes.amount);
}

/// Each reason tapes names has its own fixed reason, which travels.
#[test]
fn every_tapes_reason_maps_to_a_distinct_portable_reason() {
    use MeasurementReason::*;
    let reasons = [
        MissingCounter,
        MissingPrice,
        Unpriced,
        StoppedAttempt,
        UnreadableRecord,
        ReadWindow,
        SinceReset,
        UnestablishedScope,
        IncompleteAttribution,
        Undetermined,
        UnrecognizedUsage,
    ];
    let mapped: BTreeSet<&str> = reasons.into_iter().map(arc_reason).collect();
    assert_eq!(mapped.len(), reasons.len());
    assert!(mapped.iter().all(|reason| portable_quantity_reason(reason)));
}

/// The reader a measurement names is the release and revision Cargo.lock
/// resolved for the library this build links.
#[test]
fn the_recorded_reader_names_the_resolved_tapes_revision() {
    let lock = include_str!("../../../Cargo.lock");
    let package = lock
        .split("[[package]]")
        .find(|package| package.contains("\nname = \"agent-tapes-core\"\n"))
        .expect("Cargo.lock resolves agent-tapes-core");
    let field = |name: &str| {
        package
            .split(&format!("\n{name} = \""))
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_else(|| panic!("the package names a {name}: {package}"))
    };
    let revision = field("source")
        .rsplit('#')
        .next()
        .expect("a git source names its commit");
    assert_eq!(
        TAPES_READER,
        format!("agent-tapes-core {} {revision}", field("version"))
    );
}

#[test]
fn antigravity_served_model_and_shares_normalize_effort_suffixes() {
    use agent_tapes_core::model::{
        Model, Session, SourceDescriptor, TokenConvention, Tokens, Transcript, Truncation,
    };
    use agent_tapes_core::usage::{self, ModelUsage, UsageDetail};

    let make_usage = |model: &str, variant: Option<&str>| ModelUsage {
        model: model.to_string(),
        variant: variant.map(str::to_string),
        tokens: Some(Tokens {
            input: Some(100),
            output: Some(50),
            reasoning: None,
            cache_read: Some(0),
            cache_write: Some(0),
        }),
        cost: None,
        cost_coverage: None,
        request_count: Some(1),
        measurement_coverage: BTreeMap::new(),
        measurement_incomplete: Vec::new(),
        measurement_completeness: MeasurementCompleteness::default(),
        list_price_estimate: None,
        cache_write_by_ttl: None,
    };
    let empty_view = |by_model: Vec<ModelUsage>, model: Option<Model>| {
        let session = Session {
            id: "11111111-2222-4333-8444-000000000001".to_string(),
            source: SourceDescriptor::installed("antigravity", "/dev/null"),
            metadata: None,
            model,
            model_observation: None,
            model_selections: Vec::new(),
            launch: None,
            title: None,
            derived_title: None,
            derived_title_truncated: None,
            directory: None,
            started_at: None,
            last_activity_at: None,
            live: None,
            cost: None,
            tokens: None,
            accounting: None,
            start_uncertain: false,
            occurrence: None,
            usage_detail: (!by_model.is_empty()).then(|| UsageDetail {
                by_model: Some(by_model),
                ..UsageDetail::default()
            }),
            list_price_estimate: None,
            t3: None,
        };
        usage::usage(&Transcript {
            session,
            turns: Vec::new(),
            truncated: false,
            truncation: Truncation::default(),
            read: None,
            terminal: None,
            text_tail: None,
            artifacts: Vec::new(),
            graph: None,
            trailing_record: None,
            notes: Vec::new(),
            projection: None,
            kinds: None,
            locations: None,
        })
    };

    let single = empty_view(vec![make_usage("gemini-4-neon-xhigh", None)], None);
    assert_eq!(
        served_model(&single, "antigravity").as_deref(),
        Some("gemini-4-neon#xhigh")
    );
    // Non-Antigravity harnesses must keep hyphenated suffixes intact.
    assert_eq!(
        served_model(&single, "claude").as_deref(),
        Some("gemini-4-neon-xhigh")
    );

    let already_split = empty_view(vec![make_usage("gemini-4-neon", Some("xhigh"))], None);
    assert_eq!(
        served_model(&already_split, "antigravity").as_deref(),
        Some("gemini-4-neon#xhigh")
    );

    // Two efforts of the same Antigravity base model collapse to the base model.
    let multi_effort = empty_view(
        vec![
            make_usage("gemini-4-neon-high", None),
            make_usage("gemini-4-neon-xhigh", None),
        ],
        None,
    );
    assert_eq!(
        served_model(&multi_effort, "antigravity").as_deref(),
        Some("gemini-4-neon")
    );
    let convention = TokenConvention::of("antigravity").unwrap();
    let shares = model_shares(
        multi_effort.by_model.as_deref().unwrap(),
        &MeasurementCompleteness::default(),
        convention,
        "antigravity",
    );
    assert_eq!(shares.len(), 2);
    assert_eq!(shares[0].model, "gemini-4-neon#high");
    assert_eq!(shares[0].disjoint.uncached_input, Some(100));
    assert_eq!(shares[1].model, "gemini-4-neon#xhigh");
    assert_eq!(shares[1].disjoint.uncached_input, Some(100));

    // Session-level fallback also normalizes for Antigravity only.
    let session_only = empty_view(
        Vec::new(),
        Some(Model {
            id: "claude-opus-5-5-high".to_string(),
            variant: None,
        }),
    );
    assert_eq!(
        served_model(&session_only, "antigravity").as_deref(),
        Some("claude-opus-5-5#high")
    );
    assert_eq!(
        served_model(&session_only, "codex").as_deref(),
        Some("claude-opus-5-5-high")
    );
}

#[test]
fn antigravity_list_price_prefers_effort_row_falls_back_to_base_and_prices_mixed_efforts() {
    use agent_tapes_core::model::{
        Accounting, AccountingBasis, AccountingCoverage, Model, Session, SourceDescriptor, Tokens,
        Transcript, Truncation,
    };
    use agent_tapes_core::pricing::PriceTable;
    use agent_tapes_core::usage::{self, ModelUsage, UsageDetail};

    let make_usage = |model: &str, variant: Option<&str>, input: u64, output: u64| ModelUsage {
        model: model.to_string(),
        variant: variant.map(str::to_string),
        tokens: Some(Tokens {
            input: Some(input),
            output: Some(output),
            reasoning: None,
            cache_read: Some(0),
            cache_write: Some(0),
        }),
        cost: None,
        cost_coverage: None,
        request_count: Some(1),
        measurement_coverage: BTreeMap::new(),
        measurement_incomplete: Vec::new(),
        measurement_completeness: MeasurementCompleteness::default(),
        list_price_estimate: None,
        cache_write_by_ttl: None,
    };
    let make_facts = |by_model: Vec<ModelUsage>, model: Option<Model>| {
        let total_in: u64 = by_model
            .iter()
            .filter_map(|m| m.tokens.as_ref()?.input)
            .sum();
        let total_out: u64 = by_model
            .iter()
            .filter_map(|m| m.tokens.as_ref()?.output)
            .sum();
        let tokens = Tokens {
            input: Some(total_in),
            output: Some(total_out),
            reasoning: None,
            cache_read: Some(0),
            cache_write: Some(0),
        };
        let session = Session {
            id: "11111111-2222-4333-8444-000000000001".to_string(),
            source: SourceDescriptor::installed("antigravity", "/dev/null"),
            metadata: None,
            model,
            model_observation: None,
            model_selections: Vec::new(),
            launch: None,
            title: None,
            derived_title: None,
            derived_title_truncated: None,
            directory: None,
            started_at: None,
            last_activity_at: None,
            live: None,
            cost: None,
            tokens: Some(tokens),
            accounting: Some(Accounting {
                basis: AccountingBasis::SummedRequests,
                coverage: AccountingCoverage::Session,
                selection: None,
            }),
            start_uncertain: false,
            occurrence: None,
            usage_detail: Some(UsageDetail {
                by_model: Some(by_model),
                ..UsageDetail::default()
            }),
            list_price_estimate: None,
            t3: None,
        };
        let view = usage::usage(&Transcript {
            session,
            turns: Vec::new(),
            truncated: false,
            truncation: Truncation::default(),
            read: None,
            terminal: None,
            text_tail: None,
            artifacts: Vec::new(),
            graph: None,
            trailing_record: None,
            notes: Vec::new(),
            projection: None,
            kinds: None,
            locations: None,
        });
        normalize(&view, 0, "antigravity")
    };

    let table_hyphen_only = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon-xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }
"#,
    )
    .unwrap();
    let table_hash_only = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon#xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }
"#,
    )
    .unwrap();
    let table_base_only = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 0.5, cache_read = 0.05, cache_write_5m = 0.625, output = 2.0 }
"#,
    )
    .unwrap();
    let table_precedence = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 0.5, cache_read = 0.05, cache_write_5m = 0.625, output = 2.0 }

[[models]]
id = "gemini-4-neon#xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }

[[models]]
id = "gemini-4-neon-xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 3.0, cache_read = 0.3, cache_write_5m = 3.75, output = 12.0 }
"#,
    )
    .unwrap();
    let table_hash_vs_base = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 0.5, cache_read = 0.05, cache_write_5m = 0.625, output = 2.0 }

[[models]]
id = "gemini-4-neon#xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }
"#,
    )
    .unwrap();

    // Both unsplit (`gemini-4-neon-xhigh`, variant None) and already-split
    // (`gemini-4-neon`, variant Some("xhigh")) must resolve identically.
    let unsplit = make_facts(
        vec![make_usage("gemini-4-neon-xhigh", None, 1_000_000, 0)],
        Some(Model {
            id: "gemini-4-neon-xhigh".to_string(),
            variant: None,
        }),
    );
    let split = make_facts(
        vec![make_usage("gemini-4-neon", Some("xhigh"), 1_000_000, 0)],
        Some(Model {
            id: "gemini-4-neon".to_string(),
            variant: Some("xhigh".to_string()),
        }),
    );

    for facts in [&unsplit, &split] {
        assert_eq!(facts.served_model.as_deref(), Some("gemini-4-neon#xhigh"));
        let hyphen = list_price(facts, &table_hyphen_only);
        assert!((hyphen.amount.unwrap() - 1.0).abs() < 1e-9, "{hyphen:?}");
        assert_eq!(hyphen.models, vec!["gemini-4-neon-xhigh"]);

        let hash = list_price(facts, &table_hash_only);
        assert!((hash.amount.unwrap() - 2.0).abs() < 1e-9, "{hash:?}");
        assert_eq!(hash.models, vec!["gemini-4-neon#xhigh"]);

        let base = list_price(facts, &table_base_only);
        assert!((base.amount.unwrap() - 0.5).abs() < 1e-9, "{base:?}");
        assert_eq!(base.models, vec!["gemini-4-neon"]);

        // Precedence: `<model>-<variant>` > `<model>#<variant>` > `<model>`.
        let prec = list_price(facts, &table_precedence);
        assert!((prec.amount.unwrap() - 3.0).abs() < 1e-9, "{prec:?}");
        assert_eq!(prec.models, vec!["gemini-4-neon-xhigh"]);

        let hash_over_base = list_price(facts, &table_hash_vs_base);
        assert!(
            (hash_over_base.amount.unwrap() - 2.0).abs() < 1e-9,
            "{hash_over_base:?}"
        );
        assert_eq!(hash_over_base.models, vec!["gemini-4-neon#xhigh"]);
    }

    // Mixed-effort session: `high` falls back to base ($0.5/M) while
    // `xhigh` uses the effort-specific row ($3.0/M) -> total $3.50.
    let mixed = make_facts(
        vec![
            make_usage("gemini-4-neon-high", None, 1_000_000, 0),
            make_usage("gemini-4-neon-xhigh", None, 1_000_000, 0),
        ],
        Some(Model {
            id: "gemini-4-neon-xhigh".to_string(),
            variant: None,
        }),
    );
    assert_eq!(mixed.served_model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(mixed.by_model.len(), 2);
    let mixed_est = list_price(&mixed, &table_precedence);
    assert!(
        (mixed_est.amount.unwrap() - 3.5).abs() < 1e-9,
        "{mixed_est:?}"
    );
    assert_eq!(
        mixed_est.models,
        vec!["gemini-4-neon", "gemini-4-neon-xhigh"]
    );

    // Mixed-effort session where every effort falls back to the base row.
    let mixed_base = list_price(&mixed, &table_base_only);
    assert!(
        (mixed_base.amount.unwrap() - 1.0).abs() < 1e-9,
        "{mixed_base:?}"
    );

    // Legacy uppercase Antigravity recording (`gemini-4-neon-XHIGH`) keeps
    // normalized `#xhigh` display while matching a legacy uppercase row.
    let uppercase = make_facts(
        vec![make_usage("gemini-4-neon-XHIGH", None, 1_000_000, 0)],
        Some(Model {
            id: "gemini-4-neon-XHIGH".to_string(),
            variant: None,
        }),
    );
    assert_eq!(
        uppercase.served_model.as_deref(),
        Some("gemini-4-neon#xhigh")
    );
    let table_uppercase_only = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon-XHIGH"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }
"#,
    )
    .unwrap();
    let upper_est = list_price(&uppercase, &table_uppercase_only);
    assert!(
        (upper_est.amount.unwrap() - 2.0).abs() < 1e-9,
        "{upper_est:?}"
    );
    assert_eq!(upper_est.models, vec!["gemini-4-neon-XHIGH"]);
    // Falls back cleanly to lowercase/base rows when no uppercase row exists.
    let upper_base = list_price(&uppercase, &table_base_only);
    assert!(
        (upper_base.amount.unwrap() - 0.5).abs() < 1e-9,
        "{upper_base:?}"
    );

    // Distinct raw spellings (`gemini-4-neon-XHIGH` + `gemini-4-neon-xhigh`)
    // normalizing to one display coordinate (`gemini-4-neon#xhigh`) must
    // each price against their own exact legacy row: $2 + $4 = $6, not $8.
    let mixed_case = make_facts(
        vec![
            make_usage("gemini-4-neon-XHIGH", None, 1_000_000, 0),
            make_usage("gemini-4-neon-xhigh", None, 1_000_000, 0),
        ],
        Some(Model {
            id: "gemini-4-neon-xhigh".to_string(),
            variant: None,
        }),
    );
    assert_eq!(
        mixed_case.served_model.as_deref(),
        Some("gemini-4-neon#xhigh")
    );
    assert!(mixed_case.by_model.is_empty());
    assert_eq!(mixed_case.request_terms.raw_shares.len(), 2);
    let table_case_distinct = PriceTable::parse(
        r#"schema = "tapes-price-table/1"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }

[[models]]
id = "gemini-4-neon-XHIGH"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }

[[models]]
id = "gemini-4-neon-xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 4.0, cache_read = 0.4, cache_write_5m = 5.0, output = 16.0 }
"#,
    )
    .unwrap();
    let mixed_case_est = list_price(&mixed_case, &table_case_distinct);
    assert!(
        (mixed_case_est.amount.unwrap() - 6.0).abs() < 1e-9,
        "{mixed_case_est:?}"
    );
    assert!(mixed_case_est.gaps.is_empty(), "{mixed_case_est:?}");
    assert_eq!(
        mixed_case_est.models,
        vec!["gemini-4-neon-XHIGH", "gemini-4-neon-xhigh"]
    );
}

#[test]
fn timed_request_pricing_matches_antigravity_base_hash_and_pi_effort_rows() {
    use agent_tapes_core::model::{
        Accounting, AccountingBasis, AccountingCoverage, DisjointTokens, Model, Session,
        SourceDescriptor, TokenConvention, Tokens, Transcript, Truncation,
    };
    use agent_tapes_core::pricing::{PriceTable, RequestUses};
    use agent_tapes_core::usage::{self, ModelUsage, UsageDetail};
    use chrono::{DateTime, Utc};

    let ts = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    let one_m = Tokens {
        input: Some(1_000_000),
        output: Some(0),
        reasoning: None,
        cache_read: Some(0),
        cache_write: Some(0),
    };
    let make_usage = |model: &str, variant: Option<&str>| ModelUsage {
        model: model.to_string(),
        variant: variant.map(str::to_string),
        tokens: Some(one_m.clone()),
        cost: None,
        cost_coverage: None,
        request_count: Some(1),
        measurement_coverage: BTreeMap::new(),
        measurement_incomplete: Vec::new(),
        measurement_completeness: MeasurementCompleteness::default(),
        list_price_estimate: None,
        cache_write_by_ttl: None,
    };
    let make_timed_facts = |harness: &str, entries: &[(&str, Option<&str>, &str)]| {
        let convention = TokenConvention::of(harness).unwrap();
        let mut uses = RequestUses::default();
        let mut by_model = Vec::new();
        for (id, variant, at_str) in entries {
            let model = Model {
                id: (*id).to_string(),
                variant: variant.map(str::to_string),
            };
            let disjoint = DisjointTokens::from_native(&one_m, convention, None);
            uses.push(Some(ts(at_str)), Some(&model), &disjoint);
            by_model.push(make_usage(id, *variant));
        }
        let total = Tokens {
            input: Some(1_000_000 * entries.len() as u64),
            output: Some(0),
            reasoning: None,
            cache_read: Some(0),
            cache_write: Some(0),
        };
        let session = Session {
            id: "11111111-2222-4333-8444-000000000001".to_string(),
            source: SourceDescriptor::installed(harness, "/dev/null"),
            metadata: None,
            model: None,
            model_observation: None,
            model_selections: Vec::new(),
            launch: None,
            title: None,
            derived_title: None,
            derived_title_truncated: None,
            directory: None,
            started_at: Some(ts("2026-01-01T09:00:00Z")),
            last_activity_at: Some(ts("2026-01-01T18:00:00Z")),
            live: None,
            cost: None,
            tokens: Some(total),
            accounting: Some(Accounting {
                basis: AccountingBasis::SummedRequests,
                coverage: AccountingCoverage::Session,
                selection: None,
            }),
            start_uncertain: false,
            occurrence: None,
            usage_detail: Some(UsageDetail {
                by_model: Some(by_model),
                request_uses: Some(uses),
                ..UsageDetail::default()
            }),
            list_price_estimate: None,
            t3: None,
        };
        let view = usage::usage(&Transcript {
            session,
            turns: Vec::new(),
            truncated: false,
            truncation: Truncation::default(),
            read: None,
            terminal: None,
            text_tail: None,
            artifacts: Vec::new(),
            graph: None,
            trailing_record: None,
            notes: Vec::new(),
            projection: None,
            kinds: None,
            locations: None,
        });
        normalize(&view, 0, harness)
    };

    // 1. Timed Antigravity base row: 1M high @ 10:00 ($1) + 1M xhigh @ 17:00 ($0.50) = $1.50.
    let agy_facts = make_timed_facts(
        "antigravity",
        &[
            ("gemini-4-neon-high", None, "2026-01-01T10:00:00Z"),
            ("gemini-4-neon-xhigh", None, "2026-01-01T17:00:00Z"),
        ],
    );
    let timed_base = PriceTable::parse(
        r#"schema = "tapes-price-table/2"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }

[[models.time_of_day]]
from = "16:30"
until = "00:30"
per_million = { uncached_input = 0.5, cache_read = 0.05, cache_write_5m = 0.625, output = 2.0 }
"#,
    )
    .unwrap();
    let est_base = list_price(&agy_facts, &timed_base);
    assert!(est_base.at_most.is_none(), "{est_base:?}");
    assert!(
        (est_base.amount.unwrap() - 1.5).abs() < 1e-9,
        "{est_base:?}"
    );

    // 2. Timed Antigravity hash row: 1M high @ base ($1) + 1M xhigh @ 17:00 off-peak ($2) = $3.00.
    let timed_hash = PriceTable::parse(
        r#"schema = "tapes-price-table/2"
currency = "USD"

[[models]]
id = "gemini-4-neon"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }

[[models]]
id = "gemini-4-neon#xhigh"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 4.0, cache_read = 0.4, cache_write_5m = 5.0, output = 16.0 }

[[models.time_of_day]]
from = "16:30"
until = "00:30"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }
"#,
    )
    .unwrap();
    let est_hash = list_price(&agy_facts, &timed_hash);
    assert!(est_hash.at_most.is_none(), "{est_hash:?}");
    assert!(
        (est_hash.amount.unwrap() - 3.0).abs() < 1e-9,
        "{est_hash:?}"
    );
    assert_eq!(
        est_hash.models,
        vec!["gemini-4-neon", "gemini-4-neon#xhigh"]
    );

    // 3. Timed Pi hyphen effort row: 1M high @ base ($1) + 1M max @ 17:00 off-peak ($2) = $3.00.
    let pi_facts = make_timed_facts(
        "pi",
        &[
            ("fixture-model", Some("high"), "2026-01-01T10:00:00Z"),
            ("fixture-model", Some("max"), "2026-01-01T17:00:00Z"),
        ],
    );
    let timed_pi = PriceTable::parse(
        r#"schema = "tapes-price-table/2"
currency = "USD"

[[models]]
id = "fixture-model"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 1.0, cache_read = 0.1, cache_write_5m = 1.25, output = 4.0 }

[[models]]
id = "fixture-model-max"
effective = 2026-01-01
source = "fixture"
per_million = { uncached_input = 4.0, cache_read = 0.4, cache_write_5m = 5.0, output = 16.0 }

[[models.time_of_day]]
from = "16:30"
until = "00:30"
per_million = { uncached_input = 2.0, cache_read = 0.2, cache_write_5m = 2.5, output = 8.0 }
"#,
    )
    .unwrap();
    let est_pi = list_price(&pi_facts, &timed_pi);
    assert!(est_pi.at_most.is_none(), "{est_pi:?}");
    assert!((est_pi.amount.unwrap() - 3.0).abs() < 1e-9, "{est_pi:?}");
    assert_eq!(est_pi.models, vec!["fixture-model", "fixture-model-max"]);
}

#[test]
fn equal_length_different_digest_reconciliation_withholds_residual_without_leaking_conflict() {
    use agent_tapes_core::backend::Query;
    use agent_tapes_core::backend::{
        Backend, Listing, SourceChanged, StreamOptions, StreamedTranscript,
    };
    use agent_tapes_core::model::{
        Accounting, AccountingBasis, AccountingCoverage, Cost, KindDeclaration, Session,
        SourceDescriptor, Tokens, Transcript, Truncation, Turn, TurnSelection,
    };
    use agent_tapes_core::reconcile::{
        CounterReconciliation, CounterStatus, IdentifiedRequests, ReconciledSource, Reconciliation,
        SourceRole, RECONCILIATION_RULES,
    };
    use agent_tapes_core::usage::UsageDetail;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";
    const LENGTH: u64 = 512;
    const SHA_A: [u8; 32] = [0xaa; 32];
    const SHA_B: [u8; 32] = [0xbb; 32];

    enum ReconcileMode {
        /// Do not override `usage_reconciliation_after`; let the trait
        /// default delegate to `usage_reconciliation`.
        DefaultAfter(Reconciliation),
        /// Override `usage_reconciliation_after`, recording that it was
        /// called with the primary `StreamedTranscript`.
        PinnedAfter(Reconciliation),
        SourceChanged,
        ReadError,
    }

    struct TwoReadClaudeBackend {
        session: Session,
        primary_length: u64,
        primary_sha: [u8; 32],
        mode: ReconcileMode,
        after_called: Arc<AtomicBool>,
        after_saw_primary_length: Arc<AtomicBool>,
    }

    impl Backend for TwoReadClaudeBackend {
        fn harness(&self) -> &'static str {
            "claude"
        }

        fn available(&self) -> bool {
            true
        }

        fn list(&self, _query: &Query) -> anyhow::Result<Listing> {
            Ok(Listing {
                sessions: vec![self.session.clone()],
                ..Listing::default()
            })
        }

        fn locate(&self, id: &str) -> anyhow::Result<Option<Session>> {
            Ok((id == self.session.id).then(|| self.session.clone()))
        }

        fn transcript(&self, _session: &Session, _tail: usize) -> anyhow::Result<Transcript> {
            Ok(Transcript::new(
                self.session.clone(),
                Vec::new(),
                Truncation::default(),
                None,
                Vec::new(),
            ))
        }

        fn kinds(&self) -> KindDeclaration {
            KindDeclaration {
                recordable: TurnSelection::omit([]),
                user_default: None,
            }
        }

        fn stream_transcript_with(
            &self,
            _session: &Session,
            _replay: Option<&StreamedTranscript>,
            _options: StreamOptions,
            _turn: &mut dyn FnMut(Turn) -> anyhow::Result<()>,
        ) -> anyhow::Result<StreamedTranscript> {
            Ok(StreamedTranscript::frozen(
                self.primary_length,
                "stat:1:1:512:0:0:0:0".to_string(),
                self.primary_sha,
            ))
        }

        fn stream_session(
            &self,
            _session: &Session,
            _read: &StreamedTranscript,
        ) -> anyhow::Result<Session> {
            Ok(self.session.clone())
        }

        fn usage_reconciliation(&self, _session: &Session) -> anyhow::Result<Reconciliation> {
            match &self.mode {
                ReconcileMode::DefaultAfter(answer) | ReconcileMode::PinnedAfter(answer) => {
                    Ok(answer.clone())
                }
                ReconcileMode::SourceChanged => {
                    Err(SourceChanged("recording source changed between pinned reads").into())
                }
                ReconcileMode::ReadError => anyhow::bail!("reconciliation backend i/o error"),
            }
        }

        fn usage_reconciliation_after(
            &self,
            session: &Session,
            read: &StreamedTranscript,
        ) -> anyhow::Result<Reconciliation> {
            self.after_called.store(true, Ordering::SeqCst);
            self.after_saw_primary_length
                .store(read.source_length == self.primary_length, Ordering::SeqCst);
            match &self.mode {
                ReconcileMode::DefaultAfter(_) => self.usage_reconciliation(session),
                ReconcileMode::PinnedAfter(answer) => Ok(answer.clone()),
                ReconcileMode::SourceChanged => {
                    Err(SourceChanged("recording source changed between pinned reads").into())
                }
                ReconcileMode::ReadError => anyhow::bail!("reconciliation backend i/o error"),
            }
        }
    }

    let hex_a = hex::encode(SHA_A);
    let hex_b = hex::encode(SHA_B);
    let tokens_a = Tokens {
        input: Some(100),
        output: Some(25),
        reasoning: None,
        cache_read: Some(0),
        cache_write: Some(0),
    };
    let mut completeness_a = MeasurementCompleteness::default();
    // Attach one unrelated gap on `output` to verify unrelated gaps survive.
    completeness_a.qualify("output", MeasurementReason::StoppedAttempt);
    let session = Session {
        id: SESSION_ID.to_string(),
        source: SourceDescriptor::installed("claude", "/dev/null"),
        metadata: None,
        model: None,
        model_observation: None,
        model_selections: Vec::new(),
        launch: None,
        title: None,
        derived_title: None,
        derived_title_truncated: None,
        directory: None,
        started_at: None,
        last_activity_at: None,
        live: None,
        cost: Cost::from_written(0.03, Some(&tokens_a)),
        tokens: Some(tokens_a.clone()),
        accounting: Some(Accounting {
            basis: AccountingBasis::RecordedTotal,
            coverage: AccountingCoverage::Session,
            selection: None,
        }),
        start_uncertain: false,
        occurrence: None,
        usage_detail: Some(UsageDetail {
            measurement_completeness: completeness_a,
            ..UsageDetail::default()
        }),
        list_price_estimate: None,
        t3: None,
    };

    let make_source =
        |role: SourceRole, length: Option<u64>, sha256: Option<String>| ReconciledSource {
            role,
            agent_id: (role == SourceRole::Child).then(|| "agent-1".to_string()),
            locator: "file:/dev/null".to_string(),
            revision: Some("stat:1:1:512:0:0:0:1".to_string()),
            length,
            sha256,
            complete: true,
            records: 1,
            requests: 1,
            unkeyed: 0,
            unkeyed_tokens: None,
            unrequested: 0,
            failed: 0,
            unrecognized_usage: 0,
            skipped: 0,
            identified: Some(tokens_a.clone()),
            error: None,
        };
    let make_reconciliation = |sources: Vec<ReconciledSource>, conflict: bool| Reconciliation {
        rules: RECONCILIATION_RULES,
        sources,
        recorded: None,
        identified: IdentifiedRequests {
            identity_coverage: "validated-family",
            requests: Some(1),
            cross_recording: Some(0),
            revised: 0,
            conflicts: 0,
            conflicting: Vec::new(),
            tokens: Some(tokens_a.clone()),
            unkeyed: None,
            complete: true,
        },
        counters: vec![CounterReconciliation {
            counter: "input",
            recorded: Some(if conflict { 60 } else { 100 }),
            identified: Some(100),
            difference: Some(if conflict { -40 } else { 0 }),
            status: if conflict {
                CounterStatus::Conflict
            } else {
                CounterStatus::Reconciled
            },
            reasons: if conflict {
                vec!["recorded-below-identified"]
            } else {
                Vec::new()
            },
        }],
        by_model: Vec::new(),
        scope_established: !conflict,
        missing: if conflict {
            vec!["recorded-total-membership"]
        } else {
            Vec::new()
        },
        notes: Vec::new(),
    };

    let run_case = |mode: ReconcileMode| {
        let after_called = Arc::new(AtomicBool::new(false));
        let after_saw_primary_length = Arc::new(AtomicBool::new(false));
        let mut stores = BTreeMap::new();
        stores.insert(
            "claude".to_string(),
            vec![Box::new(TwoReadClaudeBackend {
                session: session.clone(),
                primary_length: LENGTH,
                primary_sha: SHA_A,
                mode,
                after_called: after_called.clone(),
                after_saw_primary_length: after_saw_primary_length.clone(),
            }) as Box<dyn Backend>],
        );
        let backends = Backends {
            stores: std::sync::OnceLock::from(stores),
            notes: None,
            ledger: None,
        };
        let facts = read_fresh(&backends, "claude", SESSION_ID, &Plan::default(), 0).unwrap();
        assert!(
            after_called.load(Ordering::SeqCst),
            "residual() must prefer usage_reconciliation_after"
        );
        assert!(
            after_saw_primary_length.load(Ordering::SeqCst),
            "usage_reconciliation_after must receive the primary read"
        );
        facts
    };

    let expected_digest = format!("sha256:{hex_a}");
    let assert_primary_intact = |facts: &CostFacts| {
        assert_eq!(facts.frontier, LENGTH);
        assert_eq!(facts.digest.as_deref(), Some(expected_digest.as_str()));
        assert_eq!(facts.counters.input, Some(100));
        assert_eq!(facts.counters.output, Some(25));
        assert_eq!(facts.harness_estimate_usd, Some(0.03));
        assert!(facts.incomplete.is_empty(), "{:?}", facts.incomplete);
        // Unrelated gap on `output` from A stays intact.
        assert!(
            facts
                .quantity_gaps
                .as_ref()
                .and_then(|gaps| gaps.get("output"))
                .is_some_and(|reasons| !reasons.is_empty()),
            "unrelated gap on output was lost: {:?}",
            facts.quantity_gaps
        );
        assert!(facts.portable(), "facts must stay portable: {facts:?}");
    };
    let assert_withheld = |facts: &CostFacts, expected_reason: &str| {
        assert_primary_intact(facts);
        let residual = facts
            .residual
            .as_ref()
            .expect("claude facts carry residual");
        assert_eq!(residual.unavailable.as_deref(), Some(expected_reason));
        assert!(!residual.scope_established);
        assert!(residual.counters.is_empty(), "{residual:?}");
        assert!(residual.sources.is_empty(), "{residual:?}");
        assert!(residual.missing.is_empty(), "{residual:?}");
        assert!(
            facts
                .quantity_gaps
                .as_ref()
                .and_then(|gaps| gaps.get("input"))
                .is_none_or(|reasons| !reasons.iter().any(|r| r == RESIDUAL_CONFLICT)),
            "conflict from mismatched reconciliation leaked into quantity_gaps: {:?}",
            facts.quantity_gaps
        );
        assert!(
            facts
                .disjoint
                .as_ref()
                .and_then(|d| d.gaps.as_ref())
                .and_then(|gaps| gaps.get("uncached_input"))
                .is_none_or(|reasons| !reasons.iter().any(|r| r == RESIDUAL_CONFLICT)),
            "conflict from mismatched reconciliation leaked into disjoint gaps: {:?}",
            facts.disjoint
        );
    };

    // 1. Exact match (length + sha256) is accepted.
    let matched = run_case(ReconcileMode::PinnedAfter(make_reconciliation(
        vec![make_source(
            SourceRole::Parent,
            Some(LENGTH),
            Some(hex_a.clone()),
        )],
        false,
    )));
    assert_primary_intact(&matched);
    let matched_residual = matched.residual.as_ref().unwrap();
    assert!(
        matched_residual.unavailable.is_none(),
        "{matched_residual:?}"
    );
    assert_eq!(matched_residual.counters.len(), 1);
    assert_eq!(matched_residual.counters[0].status, "reconciled");
    assert_eq!(
        matched_residual.sources[0].digest.as_deref(),
        Some(expected_digest.as_str())
    );

    // 1b. Exact match carrying a genuine conflict still qualifies A.
    let matched_conflict = run_case(ReconcileMode::PinnedAfter(make_reconciliation(
        vec![make_source(
            SourceRole::Parent,
            Some(LENGTH),
            Some(hex_a.clone()),
        )],
        true,
    )));
    assert_primary_intact(&matched_conflict);
    assert!(matched_conflict
        .residual
        .as_ref()
        .unwrap()
        .unavailable
        .is_none());
    assert!(
        matched_conflict
            .quantity_gaps
            .as_ref()
            .and_then(|gaps| gaps.get("input"))
            .is_some_and(|reasons| reasons.iter().any(|r| r == RESIDUAL_CONFLICT)),
        "matching conflict must still qualify native input counter"
    );
    assert!(
        matched_conflict
            .disjoint
            .as_ref()
            .and_then(|d| d.gaps.as_ref())
            .and_then(|gaps| gaps.get("uncached_input"))
            .is_some_and(|reasons| reasons.iter().any(|r| r == RESIDUAL_CONFLICT)),
        "matching conflict must still qualify restated disjoint uncached_input"
    );

    // 2. Equal-length different-digest substitution (with conflict ONLY in B)
    //    is withheld under both default and pinned reconciliation paths.
    for mode in [
        ReconcileMode::DefaultAfter(make_reconciliation(
            vec![make_source(
                SourceRole::Parent,
                Some(LENGTH),
                Some(hex_b.clone()),
            )],
            true,
        )),
        ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(
                SourceRole::Parent,
                Some(LENGTH),
                Some(hex_b.clone()),
            )],
            true,
        )),
    ] {
        let substituted = run_case(mode);
        assert_withheld(&substituted, RECONCILIATION_SOURCE_MISMATCH);
    }

    // 3. Missing parent source (empty or child-only) is withheld.
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            Vec::new(),
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(
                SourceRole::Child,
                Some(LENGTH),
                Some(hex_a.clone()),
            )],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );

    // 4. Duplicate parent sources are withheld.
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![
                make_source(SourceRole::Parent, Some(LENGTH), Some(hex_a.clone())),
                make_source(SourceRole::Parent, Some(LENGTH), Some(hex_b.clone())),
            ],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );

    // 5. Missing hash on parent is withheld.
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(SourceRole::Parent, Some(LENGTH), None)],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );

    // 6. Missing length on parent is withheld.
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(SourceRole::Parent, None, Some(hex_a.clone()))],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );

    // 7. Unequal length (even with matching hash, and with differing hash) is withheld.
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(
                SourceRole::Parent,
                Some(LENGTH + 1),
                Some(hex_a.clone()),
            )],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );
    assert_withheld(
        &run_case(ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(
                SourceRole::Parent,
                Some(LENGTH - 1),
                Some(hex_b.clone()),
            )],
            true,
        ))),
        RECONCILIATION_SOURCE_MISMATCH,
    );

    // 8. SourceChanged error from pinned reconciliation maps to source mismatch;
    //    generic I/O error maps to read failure.
    assert_withheld(
        &run_case(ReconcileMode::SourceChanged),
        RECONCILIATION_SOURCE_MISMATCH,
    );
    assert_withheld(
        &run_case(ReconcileMode::ReadError),
        "reconciliation read failed",
    );

    // 9. Missing primary digest (digest: None) withholds residual even when
    //    parent reports matching length and a hash.
    let matching_backend = TwoReadClaudeBackend {
        session: session.clone(),
        primary_length: LENGTH,
        primary_sha: SHA_A,
        mode: ReconcileMode::PinnedAfter(make_reconciliation(
            vec![make_source(SourceRole::Parent, Some(LENGTH), Some(hex_a))],
            true,
        )),
        after_called: Arc::new(AtomicBool::new(false)),
        after_saw_primary_length: Arc::new(AtomicBool::new(false)),
    };
    let frozen_read = StreamedTranscript::frozen(LENGTH, "stat:1:1:512:0:0:0:0".into(), SHA_A);
    let no_primary_digest = residual(&matching_backend, &session, &frozen_read, LENGTH, None);
    assert_eq!(
        no_primary_digest.unavailable.as_deref(),
        Some(RECONCILIATION_SOURCE_MISMATCH)
    );
    assert!(no_primary_digest.counters.is_empty());
    assert!(no_primary_digest.sources.is_empty());
}

#[test]
fn claude_backend_pinned_reconciliation_accepts_unchanged_or_appended_and_rejects_equal_length_rewrite(
) {
    use agent_tapes_core::backend::claude::ClaudeBackend;
    use agent_tapes_core::backend::{Backend, StreamOptions};
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let id = "22222222-2222-4222-8222-222222222222";
    let project_dir = dir.path().join("projects").join("-fixture-project");
    fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join(format!("{id}.jsonl"));

    let line_user = serde_json::json!({
        "type": "user",
        "sessionId": id,
        "uuid": "prompt-1",
        "timestamp": "2026-01-01T10:00:00Z",
        "cwd": "/fixture/project",
        "message": {"role": "user", "content": "Work."}
    })
    .to_string();
    let line_assistant = serde_json::json!({
        "type": "assistant",
        "sessionId": id,
        "uuid": "assistant-1",
        "requestId": "request-1",
        "timestamp": "2026-01-01T10:00:01Z",
        "cwd": "/fixture/project",
        "message": {
            "role": "assistant",
            "model": "fixture-model",
            "content": [{"type": "text", "text": "Done."}],
            "usage": {
                "input_tokens": 100,
                "output_tokens": 30,
                "cache_read_input_tokens": 200,
                "cache_creation_input_tokens": 40
            }
        }
    })
    .to_string();
    // Construct A and B cost-state lines with identical byte length:
    // A reconciles cleanly (inputTokens: 100); B conflicts (inputTokens:  60).
    let cost_a = format!(
        r#"{{"type":"cost-state","timestamp":"2026-01-01T10:00:02Z","sessionId":"{id}","totalCostUSD":0.03,"modelUsage":{{"fixture-model":{{"inputTokens":100,"outputTokens":30,"cacheReadInputTokens":200,"cacheCreationInputTokens":40,"costUSD":0.03}}}}}}"#
    );
    let cost_b = format!(
        r#"{{"type":"cost-state","timestamp":"2026-01-01T10:00:02Z","sessionId":"{id}","totalCostUSD":0.03,"modelUsage":{{"fixture-model":{{"inputTokens": 60,"outputTokens":30,"cacheReadInputTokens":200,"cacheCreationInputTokens":40,"costUSD":0.03}}}}}}"#
    );
    assert_eq!(cost_a.len(), cost_b.len());

    let bytes_a = format!("{line_user}\n{line_assistant}\n{cost_a}\n");
    let bytes_b = format!("{line_user}\n{line_assistant}\n{cost_b}\n");
    assert_eq!(bytes_a.len(), bytes_b.len());
    fs::write(&path, &bytes_a).unwrap();

    let backend = ClaudeBackend::new(dir.path().join("projects"));
    let session = backend.locate(id).unwrap().expect("claude session");
    let mut tally = agent_tapes_core::usage::TurnTally::default();
    let read = backend
        .stream_transcript_with(&session, None, StreamOptions::default(), &mut |turn| {
            tally.add(&turn);
            Ok(())
        })
        .unwrap();
    let whole = backend.stream_session(&session, &read).unwrap();
    let view = agent_tapes_core::usage::streamed(&whole, tally, &read);
    let facts_a = normalize(&view, 0, "claude");
    assert_eq!(facts_a.frontier, bytes_a.len() as u64);
    assert!(facts_a.digest.is_some());

    // 1. Unchanged recording: accepted.
    let ok_res = residual(
        &backend,
        &session,
        &read,
        facts_a.frontier,
        facts_a.digest.as_deref(),
    );
    assert!(ok_res.unavailable.is_none(), "{ok_res:?}");
    assert_eq!(
        ok_res.sources[0].digest.as_deref(),
        facts_a.digest.as_deref()
    );
    assert_eq!(ok_res.counters[0].status, "reconciled");

    // 2. Appended after primary read: pinned replay still reads the exact
    //    measured prefix and accepts the residual.
    let appended_line = serde_json::json!({
        "type": "assistant",
        "sessionId": id,
        "uuid": "assistant-2",
        "requestId": "request-2",
        "timestamp": "2026-01-01T10:00:05Z",
        "cwd": "/fixture/project",
        "message": {
            "role": "assistant",
            "model": "fixture-model",
            "content": [{"type": "text", "text": "More."}],
            "usage": {
                "input_tokens": 50,
                "output_tokens": 10,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        }
    })
    .to_string();
    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{appended_line}").unwrap();
    }
    let appended_res = residual(
        &backend,
        &session,
        &read,
        facts_a.frontier,
        facts_a.digest.as_deref(),
    );
    assert!(appended_res.unavailable.is_none(), "{appended_res:?}");
    assert_eq!(appended_res.sources[0].frontier, Some(facts_a.frontier));
    assert_eq!(
        appended_res.sources[0].digest.as_deref(),
        facts_a.digest.as_deref()
    );

    // 3. Equal-length in-place rewrite to B (different digest, conflict in B):
    //    withholds only the residual and leaves A's qualification untouched.
    fs::write(&path, &bytes_b).unwrap();
    let mut facts_rewritten = facts_a.clone();
    facts_rewritten.residual = Some(residual(
        &backend,
        &session,
        &read,
        facts_rewritten.frontier,
        facts_rewritten.digest.as_deref(),
    ));
    qualify_residual(&mut facts_rewritten, "claude");
    let rewritten_res = facts_rewritten.residual.as_ref().unwrap();
    assert_eq!(
        rewritten_res.unavailable.as_deref(),
        Some(RECONCILIATION_SOURCE_MISMATCH)
    );
    assert!(rewritten_res.counters.is_empty(), "{rewritten_res:?}");
    assert_eq!(facts_rewritten.counters, facts_a.counters);
    assert_eq!(facts_rewritten.digest, facts_a.digest);
    assert_eq!(facts_rewritten.quantity_gaps, facts_a.quantity_gaps);
    assert_eq!(facts_rewritten.disjoint, facts_a.disjoint);
}

#[test]
fn portable_journal_file_strips_qualifiers_and_paths_and_rejects_unsafe_names() {
    assert_eq!(
        portable_journal_file("20260101T000000Z-topic-plan.md").as_deref(),
        Some("20260101T000000Z-topic-plan.md")
    );
    assert_eq!(
        portable_journal_file(
            "/home/user/.local/ai/journals/-home-user-code-other::20260101T000000Z-topic-plan.md"
        )
        .as_deref(),
        Some("20260101T000000Z-topic-plan.md")
    );
    assert_eq!(
        portable_journal_file(
            "/home/user/.local/ai/journals/-home-user-code-other/20260101T000000Z-topic-plan.md"
        )
        .as_deref(),
        Some("20260101T000000Z-topic-plan.md")
    );
    assert_eq!(
        portable_journal_file("C:\\Users\\user\\20260101T000000Z-topic-plan.md").as_deref(),
        Some("20260101T000000Z-topic-plan.md")
    );
    assert_eq!(
        portable_journal_file("~/20260101T000000Z-topic-plan.md").as_deref(),
        Some("20260101T000000Z-topic-plan.md")
    );
    for bad in ["", ".", "..", "/tmp/dir/", "~tilde.md", "bad\nname.md"] {
        assert_eq!(
            portable_journal_file(bad),
            None,
            "expected None for {bad:?}"
        );
    }
}

fn fixture_facts(usd: Option<f64>, lineage: Option<CostLineage>) -> CostFacts {
    CostFacts {
        reader: TAPES_READER.to_string(),
        calculation: COST_CALCULATION.to_string(),
        frontier: 100,
        digest: Some("sha256:0123456789abcdef".to_string()),
        basis: Some("summed-requests".to_string()),
        coverage: Some("session".to_string()),
        source_started_at: None,
        source_start_uncertain: false,
        quantity_gaps: None,
        counters: CostCounters {
            input: Some(100),
            output: Some(50),
            ..CostCounters::default()
        },
        lineage,
        harness_estimate_usd: usd,
        incomplete: Vec::new(),
        selection: Some("active-branch".to_string()),
        disjoint: None,
        cost_coverage: None,
        events: None,
        residual: None,
        liveness: None,
        served_model: Some("fixture-model".to_string()),
        attribution_uncertain: false,
        by_model: Vec::new(),
        spans: None,
        list_price: None,
        request_terms: CostRequestTerms::default(),
    }
}

fn fixture_row(
    harness: &str,
    session: &str,
    parent: Option<&str>,
    facts: Option<CostFacts>,
) -> SessionRow {
    SessionRow {
        harness: harness.to_string(),
        session: session.to_string(),
        spans: Vec::new(),
        membership: BTreeSet::from([WorkKey::Change("chg-1".to_string())]),
        measured: Measured {
            source: if facts.is_some() {
                Source::Fresh
            } else {
                Source::Unavailable(READ_FAILED.to_string())
            },
            facts,
            conflict: None,
            retained_liveness: None,
            retained_at: None,
        },
        split: Split::Whole,
        overlap: BTreeSet::new(),
        participation: None,
        acted: BTreeSet::new(),
        liveness: None,
        agent: None,
        agent_conflict: None,
        parent: parent.map(str::to_string),
    }
}

#[test]
fn non_claude_bound_child_with_unknown_lineage_withholds_overlapping_totals() {
    let parent = fixture_row(
        "codex",
        "parent-sess",
        None,
        Some(fixture_facts(Some(0.20), Some(CostLineage::default()))),
    );
    let unknown_child = fixture_row(
        "codex",
        "child-sess",
        Some("parent-sess"),
        Some(fixture_facts(
            Some(0.10),
            Some(CostLineage {
                parent: Some("parent-sess".to_string()),
                unknown: vec!["lineage read failed".to_string()],
                ..CostLineage::default()
            }),
        )),
    );
    assert!(lineage_unknown(&unknown_child));
    let members = [&parent, &unknown_child];
    assert!(!identity_groups(&members).is_empty());
    let agg = aggregate(&members, &[], Figure::Usd, CostOutput::Json);
    assert_ne!(agg.status, "complete");
    assert!(agg.amount.is_none());
    assert!(
        agg.reasons
            .iter()
            .any(|reason| reason.contains("incomplete identity")),
        "{:?}",
        agg.reasons
    );
    assert_eq!(identity(&members)["status"], "incomplete");

    // A non-Claude bound child whose own lineage is missing is also unknown.
    let unmeasured_codex_child =
        fixture_row("codex", "child-unmeasured", Some("parent-sess"), None);
    assert!(lineage_unknown(&unmeasured_codex_child));

    // A non-Claude bound child with clean lineage is known and does not
    // spuriously withhold totals.
    let known_child = fixture_row(
        "codex",
        "child-clean",
        Some("parent-sess"),
        Some(fixture_facts(
            Some(0.10),
            Some(CostLineage {
                parent: Some("parent-sess".to_string()),
                ..CostLineage::default()
            }),
        )),
    );
    assert!(!lineage_unknown(&known_child));
    assert!(identity_groups(&[&parent, &known_child]).is_empty());

    // A Claude native child's identity comes from its parent's recording
    // even when unmeasured.
    let claude_child = fixture_row("claude", "p::agent-1", Some("p"), None);
    assert!(!lineage_unknown(&claude_child));
}

#[test]
fn sanitized_facts_sanitizes_estimate_parts_and_preserves_valid_spans() {
    let mut dirty_part = fixture_facts(Some(-5.0), Some(CostLineage::default()));
    dirty_part.reader = "/private/path/reader".to_string();
    dirty_part.served_model = Some("bad/model\nname".to_string());
    dirty_part.incomplete = vec!["/secret/file.jsonl".to_string()];

    let zero_with_tokens_part = fixture_facts(Some(0.0), Some(CostLineage::default()));

    let mut outer = fixture_facts(Some(0.05), Some(CostLineage::default()));
    outer.spans = Some(CostSpans {
        unsplit: None,
        segments: vec![CostSegment {
            from: None,
            to: None,
            work: vec!["change:chg-1".to_string()],
            runs: Vec::new(),
            requests: 2,
            facts: Box::new(fixture_facts(Some(0.05), Some(CostLineage::default()))),
            estimates: vec![
                CostEstimatePart {
                    from: None,
                    to: None,
                    work: Some("change:chg-1".to_string()),
                    requests: 1,
                    facts: Box::new(dirty_part),
                },
                CostEstimatePart {
                    from: None,
                    to: None,
                    work: Some("change:chg-2".to_string()),
                    requests: 1,
                    facts: Box::new(zero_with_tokens_part),
                },
            ],
        }],
        remainder: None,
        remainder_requests: 0,
        whole: Some(Box::new(fixture_facts(
            Some(0.05),
            Some(CostLineage::default()),
        ))),
        estimate: Some(CostEstimate {
            basis: "working-stretch".to_string(),
            idle_ms: DEFAULT_IDLE_MS,
            withheld: Some("/nonportable/path".to_string()),
        }),
    });

    let sanitized = sanitized_facts(&outer);
    let spans = sanitized
        .spans
        .as_ref()
        .expect("sanitized estimate parts must keep retained spans intact");
    assert!(spans.portable());
    assert_eq!(
        spans
            .estimate
            .as_ref()
            .and_then(|est| est.withheld.as_deref()),
        Some("retained measurement gap")
    );

    let part_zero = &spans.segments[0].estimates[0].facts;
    assert_eq!(part_zero.reader, "retained metadata unavailable");
    assert_eq!(part_zero.served_model, None);
    assert_eq!(part_zero.harness_estimate_usd, None);
    assert!(part_zero
        .quantity_gaps
        .as_ref()
        .and_then(|gaps| gaps.get("usd"))
        .is_some_and(|reasons| reasons.iter().any(|r| r.contains("invalid"))));

    let part_one = &spans.segments[0].estimates[1].facts;
    assert_eq!(part_one.harness_estimate_usd, None);
    assert!(part_one
        .quantity_gaps
        .as_ref()
        .and_then(|gaps| gaps.get("usd"))
        .is_some_and(|reasons| reasons.iter().any(|r| r.contains("zero price"))));
}

#[test]
fn unrelated_change_gap_does_not_silence_open_executor_liveness() {
    assert!(!is_repository_gap(
        &json!({"record": "chg-other:evt-1", "reason": "ledger record unreadable"})
    ));
    assert!(!is_repository_gap(
        &json!({"record": "changes", "reason": "ledger directory unavailable"})
    ));
    assert!(is_repository_gap(
        &json!({"record": "repository:evt-1", "reason": "ledger record unreadable"})
    ));
    assert!(is_repository_gap(
        &json!({"record": "import:batch-1", "reason": "published import unreadable"})
    ));

    let open_span = Span {
        dispatch_event_id: "evt-dispatch-1".to_string(),
        dispatched_at: chrono::Utc::now(),
        ended_at: None,
        route: None,
        forked_from: None,
        parent: None,
        caller: None,
        handle: None,
        role: None,
        round: None,
        work: WorkKey::Change("chg-1".to_string()),
    };
    let fresh_measured = Measured {
        source: Source::Fresh,
        facts: Some(fixture_facts(Some(0.05), Some(CostLineage::default()))),
        conflict: None,
        retained_liveness: None,
        retained_at: None,
    };
    let retained_measured = Measured {
        source: Source::Retained("evt-ret".to_string(), "source missing".to_string()),
        facts: Some(fixture_facts(Some(0.05), Some(CostLineage::default()))),
        conflict: None,
        retained_liveness: None,
        retained_at: None,
    };

    // Repository scope complete (e.g. only an unrelated change gap): open
    // executor dispatch reports missing run end and stays non-final.
    let with_repo_complete = SessionLiveness::executor(
        &fresh_measured,
        Liveness::Unknown("unavailable"),
        std::slice::from_ref(&open_span),
        true,
    );
    assert!(with_repo_complete
        .incomplete
        .as_deref()
        .is_some_and(
            |reason| reason.contains("evt-dispatch-1") && reason.contains("no recorded run end")
        ));
    assert_eq!(with_repo_complete.json()["final"], false);

    // Repository scope incomplete: unknown liveness or stale retained facts
    // must still keep the open executor non-final rather than silencing it.
    let repo_gap_unknown = SessionLiveness::executor(
        &fresh_measured,
        Liveness::Unknown("unavailable"),
        std::slice::from_ref(&open_span),
        false,
    );
    assert!(repo_gap_unknown.incomplete.is_some());
    assert!(!repo_gap_unknown.running());
    assert!(with_repo_complete.running());
    assert_eq!(repo_gap_unknown.json()["final"], false);

    let repo_gap_stale_retained = SessionLiveness::executor(
        &retained_measured,
        Liveness::Ended,
        std::slice::from_ref(&open_span),
        false,
    );
    assert_eq!(
        repo_gap_stale_retained.incomplete.as_deref(),
        Some(RETAINED_BEFORE_END)
    );
    assert_eq!(repo_gap_stale_retained.json()["final"], false);
    assert!(!repo_gap_stale_retained.running());

    // Fresh read with agent-status confirming Ended is final even when
    // repository scope had an unreadable record.
    let repo_gap_confirmed_ended = SessionLiveness::executor(
        &fresh_measured,
        Liveness::Ended,
        std::slice::from_ref(&open_span),
        false,
    );
    assert_eq!(repo_gap_confirmed_ended.incomplete, None);
    assert_eq!(repo_gap_confirmed_ended.json()["final"], true);

    // Verify `read_ledger` keeps `repository_complete = true` while marking
    // `complete = false` when only a peer change directory has a corrupt file.
    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::for_tests(&tmp.path().join("store"));
    let bad_dir = store.root.join("changes/chg-bad/events");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::write(bad_dir.join("evt-corrupt.json"), "not json").unwrap();
    let backends = Backends::default();
    let snapshot = LedgerSnapshot::read(&store, &backends, false);
    let selection = Selection {
        target: json!({"kind": "change", "id": "chg-1"}),
        items: vec![WorkItem {
            key: WorkKey::Change("chg-1".to_string()),
            lineage: Vec::new(),
            journal_members: BTreeSet::new(),
            source: None,
            complete: true,
        }],
        gaps: Vec::new(),
        ledger_gaps: Vec::new(),
        readable: true,
    };
    let assigned = Assigned {
        runs: BTreeMap::new(),
        sessions: BTreeMap::new(),
        dispatches: BTreeMap::new(),
        bound: BTreeSet::new(),
    };
    let ledger = read_ledger(&snapshot, &selection, &assigned);
    assert!(!ledger.complete);
    assert!(ledger.repository_complete);
}

#[test]
fn backends_for_notes_shares_ledger_snapshot_across_multiple_changes() {
    use crate::store::LocalEvent;

    let tmp = tempfile::TempDir::new().unwrap();
    let store = Store::for_tests(&tmp.path().join("store"));
    let open = |change_id: &str| {
        let mut opened = LocalEvent::draft(
            serde_json::from_value(json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "",
                "repository_id": "repo",
                "change_id": change_id,
                "actor": "tester",
                "created_at": "2026-10-01T00:00:00Z",
                "event_type": "change-opened",
                "slug": change_id,
                "title": change_id,
                "profile": "default",
                "branch": format!("arc/{change_id}"),
                "target_branch": "master",
                "base": "1111111111111111111111111111111111111111",
            }))
            .unwrap(),
        );
        store.append_local_event(&mut opened).unwrap();
    };
    open("chg-note-a");
    open("chg-note-b");

    let shared = Backends::for_notes(2);
    let first = shared.ledger_snapshot(&store, false);
    let again = shared.ledger_snapshot(&store, false);
    assert!(std::sync::Arc::ptr_eq(&first, &again));
    assert_eq!(first.change_ids, ["chg-note-a", "chg-note-b"]);

    // A record published between two changes is read by the second.
    open("chg-note-c");
    let moved = shared.ledger_snapshot(&store, false);
    assert_eq!(moved.change_ids, ["chg-note-a", "chg-note-b", "chg-note-c"]);

    let unshared = Backends::default().ledger_snapshot(&store, false);
    assert!(!std::sync::Arc::ptr_eq(&moved, &unshared));
    assert_eq!(unshared.change_ids, moved.change_ids);
}

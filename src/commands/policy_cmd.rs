//! Read and write repository-local operator policy.

use crate::commands::Ctx;
use crate::gitio;
use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::DirBuilderExt;

pub fn path(ctx: &Ctx) -> Result<i32> {
    let top = gitio::toplevel(&ctx.cwd)?;
    println!("{}", crate::policy::operator_path(&top)?.display());
    Ok(0)
}

pub fn write(ctx: &Ctx, text: &str) -> Result<i32> {
    let top = gitio::toplevel(&ctx.cwd)?;
    let path = crate::policy::operator_path(&top)?;
    crate::policy::validate_operator_text(text)
        .with_context(|| format!("invalid {}", path.display()))?;
    crate::gates::validate_operator_text(text)?;
    let _publication = crate::policy::lock_publication(&path)?;
    let parent = path
        .parent()
        .context("operator policy path has no parent")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .or_else(|error| if parent.is_dir() { Ok(()) } else { Err(error) })
        .with_context(|| format!("cannot create {}", parent.display()))?;
    super::write_atomically(&path, text.as_bytes(), super::FileMode::Create(0o600))?;
    println!("operator policy written: {}", path.display());
    Ok(0)
}

pub fn show(ctx: &Ctx) -> Result<i32> {
    let top = gitio::toplevel(&ctx.cwd)?;
    let policy = crate::policy::load(&top)?;
    let gates = crate::gates::inspect(&top)?;
    let operator_path = crate::policy::operator_path(&top)?;
    println!("operator policy: {}", operator_path.display());
    println!("effective policy:");
    println!(
        "  replica = {} (operator-only; {})",
        serde_json::to_string(&policy.replica)?,
        operator_path.display()
    );
    let forbid_self_approval = policy.policy.forbid_self_approval.to_string();
    print_rule(
        "policy.forbid_self_approval",
        &forbid_self_approval,
        &format!("policy.forbid_self_approval={forbid_self_approval}"),
        &policy.sources,
    );
    let require_declared_actor = policy.policy.require_declared_actor.to_string();
    print_rule(
        "policy.require_declared_actor",
        &require_declared_actor,
        &format!("policy.require_declared_actor={require_declared_actor}"),
        &policy.sources,
    );
    let debt_count_threshold = option_value(policy.policy.debt_count_threshold);
    print_rule(
        "policy.debt_count_threshold",
        &debt_count_threshold,
        &format!("policy.debt_count_threshold={debt_count_threshold}"),
        &policy.sources,
    );
    let debt_age_threshold = option_value(policy.policy.debt_age_threshold_seconds);
    print_rule(
        "policy.debt_age_threshold_seconds",
        &debt_age_threshold,
        &format!("policy.debt_age_threshold_seconds={debt_age_threshold}"),
        &policy.sources,
    );
    let free_floor = option_value(policy.policy.worktree_free_floor_bytes);
    print_rule(
        "policy.worktree_free_floor_bytes",
        &free_floor,
        &format!("policy.worktree_free_floor_bytes={free_floor}"),
        &policy.sources,
    );
    let scope_growth_factor = option_value(policy.policy.scope_growth_advisory_factor);
    print_rule(
        "policy.scope_growth_advisory_factor",
        &scope_growth_factor,
        &format!("policy.scope_growth_advisory_factor={scope_growth_factor}"),
        &policy.sources,
    );
    let scope_growth_lines = option_value(policy.policy.scope_growth_advisory_lines);
    print_rule(
        "policy.scope_growth_advisory_lines",
        &scope_growth_lines,
        &format!("policy.scope_growth_advisory_lines={scope_growth_lines}"),
        &policy.sources,
    );
    let scope_new_files = option_value(policy.policy.scope_new_files_advisory);
    print_rule(
        "policy.scope_new_files_advisory",
        &scope_new_files,
        &format!("policy.scope_new_files_advisory={scope_new_files}"),
        &policy.sources,
    );
    let provenance = policy.provenance.git_identity.as_str();
    print_rule(
        "provenance.git_identity",
        provenance,
        &format!("provenance.git_identity={provenance}"),
        &policy.sources,
    );
    match policy.candidates.evaluation_reuse {
        Some(reuse) => {
            let reuse = reuse.as_str();
            print_rule(
                "candidates.evaluation_reuse",
                reuse,
                &format!("candidates.evaluation_reuse={reuse}"),
                &policy.sources,
            );
        }
        None => println!(
            "  candidates.evaluation_reuse = none (undeclared; no default, and candidate \
             selection requires one)"
        ),
    }
    let review_rounds = option_value(policy.review.rounds);
    print_rule(
        "review.rounds",
        &review_rounds,
        &format!("review.rounds={review_rounds}"),
        &policy.sources,
    );
    let final_round_max_lines = option_value(policy.review.final_round_max_lines);
    print_rule(
        "review.final_round_max_lines",
        &final_round_max_lines,
        &format!("review.final_round_max_lines={final_round_max_lines}"),
        &policy.sources,
    );
    for item in &policy.review.checklist {
        print_rule(
            &format!("review.checklist[{item:?}]"),
            item,
            &format!("review.checklist[{item:?}]"),
            &policy.sources,
        );
    }
    for pattern in &policy.danger.paths {
        print_rule(
            &format!("danger.paths[{pattern:?}]"),
            "dangerous",
            &format!("danger.paths[{pattern:?}]"),
            &policy.sources,
        );
    }
    for pattern in &policy.danger.acknowledged_safe {
        print_rule(
            &format!("danger.acknowledged_safe[{pattern:?}]"),
            "acknowledged safe",
            &format!("danger.acknowledged_safe[{pattern:?}]"),
            &policy.sources,
        );
    }
    for root in &policy.danger.source_roots {
        print_rule(
            &format!("danger.source_roots[{root:?}]"),
            "closed classification root",
            &format!("danger.source_roots[{root:?}]"),
            &policy.sources,
        );
    }
    let effective_scalars = [
        format!("policy.forbid_self_approval={forbid_self_approval}"),
        format!("policy.require_declared_actor={require_declared_actor}"),
        format!("policy.debt_count_threshold={debt_count_threshold}"),
        format!("policy.debt_age_threshold_seconds={debt_age_threshold}"),
        format!("policy.worktree_free_floor_bytes={free_floor}"),
        format!("policy.scope_growth_advisory_factor={scope_growth_factor}"),
        format!("policy.scope_growth_advisory_lines={scope_growth_lines}"),
        format!("policy.scope_new_files_advisory={scope_new_files}"),
        format!("provenance.git_identity={provenance}"),
        format!("review.rounds={review_rounds}"),
        format!("review.final_round_max_lines={final_round_max_lines}"),
    ];
    for (rule, sources) in policy.sources.as_map() {
        let effective_reuse = policy
            .candidates
            .evaluation_reuse
            .map(|reuse| format!("candidates.evaluation_reuse={}", reuse.as_str()));
        if (rule.starts_with("policy.")
            || rule.starts_with("provenance.")
            || rule.starts_with("candidates.")
            || rule.starts_with("review.rounds=")
            || rule.starts_with("review.final_round_max_lines="))
            && !effective_scalars.contains(&rule)
            && effective_reuse.as_ref() != Some(&rule)
        {
            println!("declaration {rule}: declared by {}", sources.join(", "));
        }
    }
    for (name, gate) in &gates.gates {
        println!(
            "gate {name}: command = {:?}; profiles = {}; timeout = {}; environment = {:?}; events = {}; selector = {:?}; declared by {}",
            gate.command,
            if gate.profiles.is_empty() {
                "all".to_string()
            } else {
                gate.profiles.join(", ")
            },
            option_value(gate.timeout),
            gate.environment.as_deref().unwrap_or("none"),
            if gate.events.is_empty() { "all".to_owned() } else {
                gate.events.iter().map(|event| match event {
                    crate::model::GateEvent::Integration => "integration",
                    crate::model::GateEvent::Publication => "publication",
                }).collect::<Vec<_>>().join(", ")
            },
            gate.selector.as_deref().unwrap_or("none"),
            gate.declared_by.join(", ")
        );
    }
    for conflict in &gates.conflicts {
        let declarations = conflict
            .declarations
            .iter()
            .map(crate::gates::GateDeclaration::describe)
            .collect::<Vec<_>>()
            .join("; ");
        println!("gate conflict {}: {declarations}", conflict.name);
    }
    Ok(0)
}

fn print_rule(name: &str, value: &str, source_key: &str, sources: &crate::policy::PolicySources) {
    let source = sources.sources_for(source_key);
    if source.is_empty() {
        println!("  {name} = {value} (Arc default)");
    } else {
        println!("  {name} = {value} (declared by {})", source.join(", "));
    }
}

fn option_value<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|item| item.to_string())
        .unwrap_or_else(|| "none".to_string())
}

use super::*;

/// The registration a command names: its journal directory, its slug, or
/// the anchor the registry reports for it.
pub(super) fn find_registration(
    cfg: &crate::config::Config,
    named: &str,
) -> Result<crate::registry::Project> {
    let path = crate::config::expand_tilde(named)?;
    let mut matches: Vec<crate::registry::Project> = crate::registry::projects(cfg)?
        .into_iter()
        .filter(|project| {
            project.slug == named
                || project.journal_dir == path
                || project.anchor.as_deref() == Some(path.as_path())
        })
        .collect();
    match matches.len() {
        0 => anyhow::bail!(
            "no registration is named {named}; name its journal directory, slug, or anchor \
             as `arc workspace backlog --unreachable` or `--retired` prints them"
        ),
        1 => Ok(matches.remove(0)),
        _ => anyhow::bail!(
            "{named} names {} registrations; name one by its journal directory: {}",
            matches.len(),
            matches
                .iter()
                .map(|project| project.journal_dir.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// What a retired registration's ledger still owes.
#[derive(Serialize, Default)]
pub(super) struct LedgerHoldings {
    /// The ledger read, or null when none was found.
    root: Option<String>,
    open_changes: Vec<String>,
    owed_debts: Vec<String>,
}

/// The ledger a registration whose anchor is gone can still have: one kept
/// under `data_root`. A ledger inside the project's Git directory went with
/// the anchor.
pub(super) fn registration_ledger(
    cfg: &crate::config::Config,
    anchor: &Path,
) -> Result<LedgerHoldings> {
    let Some(data_root) = &cfg.data_root else {
        return Ok(LedgerHoldings::default());
    };
    let root = data_root.join(crate::config::path_slug(anchor));
    let Some(store) = Store::open_at(&root)? else {
        return Ok(LedgerHoldings::default());
    };
    let mut holdings = LedgerHoldings {
        root: Some(root.display().to_string()),
        ..LedgerHoldings::default()
    };
    for state in store.readable_states_shared()?.values() {
        if !state.is_closed() {
            holdings.open_changes.push(state.change_id.clone());
        }
        if state.debt_outstanding() {
            holdings.owed_debts.push(state.change_id.clone());
        }
    }
    Ok(holdings)
}

/// The outcome of `workspace retire` or `workspace restore`.
#[derive(Serialize)]
pub(super) struct RetirementReport {
    schema: &'static str,
    /// `retire` or `restore`.
    operation: &'static str,
    dry_run: bool,
    slug: String,
    journal_dir: String,
    anchor: Option<String>,
    anchor_exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    holdings: Option<crate::journal::JournalHoldings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ledger: Option<LedgerHoldings>,
    /// Artifacts moved to the cold archive, shelved as unresolved.
    archived: Vec<String>,
    /// The retirement in force once the command finished, or null.
    retirement: Option<crate::journal::Retirement>,
    /// Why nothing was written, when the command refused.
    refused: Option<String>,
}

pub(super) const RETIREMENT_SCHEMA: &str = "arc-workspace-retirement/1";

impl RetirementReport {
    fn render(&self) {
        println!("registration: {}", self.slug);
        println!("  journal: {}", self.journal_dir);
        match &self.anchor {
            Some(anchor) => println!(
                "  anchor: {anchor} ({})",
                if self.anchor_exists {
                    "exists"
                } else {
                    "missing"
                }
            ),
            None => println!("  anchor: none recorded"),
        }
        if let Some(holdings) = &self.holdings {
            println!("unresolved artifacts: {}", holdings.unresolved.len());
            for held in &holdings.unresolved {
                let questions = match held.open_questions {
                    0 => String::new(),
                    count => format!("  ({count} open questions)"),
                };
                println!("  {}  {}{questions}", held.kind, held.file);
            }
            for claim in &holdings.claims {
                println!(
                    "  claim {} on {} by {} via {} ({})",
                    claim.claim_id,
                    claim.file,
                    claim.actor,
                    claim.harness,
                    if claim.active { "active" } else { "expired" }
                );
            }
            for file in &holdings.pending {
                println!("  unfinished transition or storage move: {file}");
            }
            if !holdings.workbenches.is_empty() {
                println!(
                    "open workbenches: {} (they stay in the journal with their records)",
                    holdings.workbenches.len()
                );
                for workbench in &holdings.workbenches {
                    println!(
                        "  {}  {}; {}",
                        workbench.name(),
                        workbench.facts(),
                        workbench.purpose()
                    );
                }
            }
        }
        if let Some(ledger) = &self.ledger {
            match &ledger.root {
                Some(root) => {
                    println!("ledger: {root}");
                    for change in &ledger.open_changes {
                        println!("  open change {change}");
                    }
                    for change in &ledger.owed_debts {
                        println!("  owed debt on {change}");
                    }
                }
                None => println!("ledger: none found"),
            }
        }
        if let Some(refused) = &self.refused {
            println!("refused: {refused}");
            return;
        }
        if self.dry_run {
            let archive = self
                .holdings
                .as_ref()
                .map_or(0, |holdings| holdings.unresolved.len());
            if archive > 0 {
                println!("dry run: would archive {archive} unresolved artifacts and retire the registration; nothing written");
            } else {
                println!("dry run: would retire the registration; nothing written");
            }
            return;
        }
        for file in &self.archived {
            println!("archived: {file}");
        }
        match &self.retirement {
            Some(retirement) => {
                println!(
                    "retired: {}: {}",
                    retirement.anchor,
                    retirement.reason.as_deref().unwrap_or("")
                );
                println!(
                    "history: ARC_JOURNAL_DIR={} arc journal show <file> reads hot, then archived artifacts",
                    self.journal_dir
                );
                println!(
                    "restore: arc workspace restore {} --reason <text>",
                    self.journal_dir
                );
            }
            None => {
                println!("restored: {}", self.anchor.as_deref().unwrap_or(&self.slug));
                println!("archived artifacts stay archived; `arc journal unarchive <file>` in the project's checkout brings each back");
            }
        }
    }

    fn emit(&self, json: bool) -> Result<i32> {
        if json {
            println!("{}", serde_json::to_string_pretty(self)?);
        } else {
            self.render();
        }
        Ok(if self.refused.is_some() { 1 } else { 0 })
    }
}

pub(super) fn require_reason(reason: &str) -> Result<()> {
    ensure!(!reason.trim().is_empty(), "--reason must not be empty");
    Ok(())
}

/// Retire a registration whose project is gone, after showing what it holds.
pub(super) fn workspace_retire(
    ctx: &Ctx,
    named: &str,
    reason: &str,
    archive_unresolved: bool,
    dry_run: bool,
    json: bool,
) -> Result<i32> {
    require_reason(reason)?;
    let cfg = crate::config::load()?;
    let project = find_registration(&cfg, named)?;
    let holdings = crate::journal::journal_holdings(&project.journal_dir)?;
    let ledger = match project.anchor.as_deref() {
        Some(anchor) => registration_ledger(&cfg, anchor)?,
        None => LedgerHoldings::default(),
    };
    let anchor = project.anchor.as_ref().map(|p| p.display().to_string());
    let refused = if let Some(retirement) = &project.retired {
        Some(format!(
            "already retired at {}; `arc workspace restore` ends a retirement",
            retirement.retired_at
        ))
    } else if anchor.is_none() {
        Some(
            "the journal records no anchor and its name resolves to no single path; \
             adopt it from its project's checkout with `arc journal rebind <dir>`"
                .to_string(),
        )
    } else if project.reachable {
        Some(
            "the anchor exists; retirement is for a registration whose project is gone. \
             A project that moved is adopted from its new checkout with `arc journal rebind <dir>`"
                .to_string(),
        )
    } else if !ledger.open_changes.is_empty() || !ledger.owed_debts.is_empty() {
        Some(format!(
            "its ledger holds {} open changes and {} owed debts; close or abandon the changes \
             and discharge or waive the debts first",
            ledger.open_changes.len(),
            ledger.owed_debts.len()
        ))
    } else if holdings.blocks_archiving() {
        Some(
            "unfinished transitions or storage moves, or active claims, hold the journal; \
             finish them or let the claims end first"
                .to_string(),
        )
    } else if !holdings.unresolved.is_empty() && !archive_unresolved {
        Some(format!(
            "{} unresolved artifacts; resolve them, or pass --archive-unresolved to shelve them \
             in the cold archive with the retirement",
            holdings.unresolved.len()
        ))
    } else {
        None
    };
    let mut report = RetirementReport {
        schema: RETIREMENT_SCHEMA,
        operation: "retire",
        dry_run,
        slug: project.slug.clone(),
        journal_dir: project.journal_dir.display().to_string(),
        anchor_exists: project.reachable,
        anchor,
        holdings: Some(holdings),
        ledger: Some(ledger),
        archived: Vec::new(),
        retirement: project.retired.clone(),
        refused,
    };
    if report.refused.is_some() || dry_run {
        return report.emit(json);
    }
    let anchor = report
        .anchor
        .clone()
        .expect("a refused retirement has no anchor");
    report.archived = crate::journal::retire_registration(
        ctx,
        &project.journal_dir,
        &anchor,
        reason.trim(),
        archive_unresolved,
    )?;
    report.retirement = crate::journal::registration_retirement(&project.journal_dir)?;
    report.emit(json)
}

/// End a registration's retirement.
pub(super) fn workspace_restore(ctx: &Ctx, named: &str, reason: &str, json: bool) -> Result<i32> {
    require_reason(reason)?;
    let cfg = crate::config::load()?;
    let project = find_registration(&cfg, named)?;
    let mut report = RetirementReport {
        schema: RETIREMENT_SCHEMA,
        operation: "restore",
        dry_run: false,
        slug: project.slug.clone(),
        journal_dir: project.journal_dir.display().to_string(),
        anchor: project.anchor.as_ref().map(|p| p.display().to_string()),
        anchor_exists: project.reachable,
        holdings: None,
        ledger: None,
        archived: Vec::new(),
        retirement: project.retired.clone(),
        refused: None,
    };
    if project.retired.is_none() {
        report.refused = Some("the registration is not retired".to_string());
        return report.emit(json);
    }
    crate::journal::restore_registration(ctx, &project.journal_dir, reason.trim())?;
    report.retirement = None;
    report.emit(json)
}

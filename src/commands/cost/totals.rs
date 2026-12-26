use super::*;

pub(super) fn round_amount(value: f64) -> f64 {
    let scaled = value * 1e10;
    if (value != 0.0 && value.abs() < 1e-10) || !scaled.is_finite() {
        value
    } else {
        scaled.round() / 1e10
    }
}

/// Connected components include named relatives outside the selected figure.
pub(super) fn lineage_groups(sessions: &[SessionRow]) -> Vec<BTreeSet<String>> {
    // A spawn a binding identified is a parent and a child with recordings of
    // their own, not one recording copying another, so it groups nothing.
    let spawns: BTreeSet<(String, String)> = sessions
        .iter()
        .filter_map(|row| {
            let parent = row.parent.as_ref()?;
            Some((format!("{}:{parent}", row.harness), row.key()))
        })
        .collect();
    // A Claude child recording can hold a request its parent's recording
    // holds too. Unless the family's reconciliation shows the parent's own
    // requests and each child's add up to its identified union, a measured
    // parent and its bound child may overlap.
    let shares_requests = |row: &SessionRow| -> Option<String> {
        let parent = row.parent.as_ref().filter(|_| row.harness == "claude")?;
        let parent = sessions
            .iter()
            .find(|candidate| candidate.harness == row.harness && &candidate.session == parent)?;
        let facts = parent.measured.facts.as_ref()?;
        (family_reconciliation(facts.residual.as_ref())["status"] != "conserved")
            .then(|| parent.key())
    };
    let spawned =
        |parent: &str, child: &str| spawns.contains(&(parent.to_string(), child.to_string()));
    let mut groups: Vec<BTreeSet<String>> = Vec::new();
    for row in sessions {
        let mut group = BTreeSet::from([row.key()]);
        group.extend(shares_requests(row));
        for origin in row
            .spans
            .iter()
            .filter_map(|span| span.forked_from.as_ref())
        {
            group.insert(format!("{}:{origin}", row.harness));
        }
        if let Some(lineage) = row
            .measured
            .facts
            .as_ref()
            .and_then(|facts| facts.lineage.as_ref())
        {
            if let Some(parent) = &lineage.parent {
                let parent = format!("{}:{parent}", row.harness);
                if !spawned(&parent, &row.key()) {
                    group.insert(parent);
                }
            }
            if let Some(origin) = &lineage.forked_from {
                group.insert(format!("{}:{origin}", row.harness));
            }
            for child in &lineage.children {
                let child = format!("{}:{}", child.harness, child.session);
                if !spawned(&row.key(), &child) {
                    group.insert(child);
                }
            }
        }
        let mut index = 0;
        while index < groups.len() {
            if !group.is_disjoint(&groups[index]) {
                group.extend(groups.remove(index));
                index = 0;
            } else {
                index += 1;
            }
        }
        groups.push(group);
    }
    groups
}

pub(super) fn identity_groups(members: &[&SessionRow]) -> Vec<Vec<String>> {
    let keys: BTreeSet<String> = members.iter().map(|row| row.key()).collect();
    if members.len() > 1 && members.iter().any(|row| lineage_unknown(row)) {
        return vec![keys.into_iter().collect()];
    }
    members
        .iter()
        .map(|row| row.overlap.intersection(&keys).cloned().collect::<Vec<_>>())
        .filter(|group| group.len() > 1)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Whether a row's recorded relatives are unknown, so it may overlap any
/// other. A Claude native child's identity is its parent's recording naming
/// it, whether or not it was measured; any other harness's bound child is a
/// standalone session whose own lineage establishes its relatives.
pub(super) fn lineage_unknown(row: &SessionRow) -> bool {
    if row.parent.is_some() && row.harness == "claude" {
        return false;
    }
    row.measured
        .facts
        .as_ref()
        .and_then(|facts| facts.lineage.as_ref())
        .is_none_or(|lineage| !lineage.unknown.is_empty())
}

/// One reported quantity: the harness-written dollar figure, the list-price
/// estimate, a native counter in its harness's own convention, or a
/// disjoint token category.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Figure {
    Usd,
    ListPrice,
    Native(&'static str),
    Disjoint(&'static str),
}

pub(super) fn figures() -> impl Iterator<Item = Figure> {
    [Figure::Usd, Figure::ListPrice]
        .into_iter()
        .chain(CATEGORIES.into_iter().map(Figure::Native))
        .chain(DISJOINT.into_iter().map(Figure::Disjoint))
}

/// The accounting domain a figure adds within. Native counters and dollar
/// figures add within one harness and basis; disjoint categories and the
/// list prices of them add across harnesses within one basis.
pub(super) fn domain(row: &SessionRow, figure: Figure) -> (Option<&str>, Option<&str>) {
    let basis = row
        .measured
        .facts
        .as_ref()
        .and_then(|facts| facts.basis.as_deref());
    match figure {
        Figure::Disjoint(_) | Figure::ListPrice => (None, basis),
        _ => (Some(row.harness.as_str()), basis),
    }
}

/// The members of each accounting domain of one figure. A session with no
/// measurement has no basis of its own, so it joins every domain of its
/// harness, or every domain when the figure adds across harnesses, and
/// qualifies each one it could belong to.
pub(super) type Domain<'a> = (Option<&'a str>, Option<&'a str>);

pub(super) fn partitions<'a>(
    members: &[&'a SessionRow],
    figure: Figure,
) -> BTreeMap<Domain<'a>, Vec<&'a SessionRow>> {
    let (measured, unmeasured): (Vec<&SessionRow>, Vec<&SessionRow>) =
        members.iter().partition(|row| row.measured.facts.is_some());
    let mut domains: BTreeMap<Domain<'a>, Vec<&'a SessionRow>> = BTreeMap::new();
    for row in measured {
        domains.entry(domain(row, figure)).or_default().push(row);
    }
    for row in unmeasured {
        let (harness, _) = domain(row, figure);
        let mut joined = false;
        for (key, partition) in &mut domains {
            if key.0 == harness {
                partition.push(row);
                joined = true;
            }
        }
        if !joined {
            domains.entry(domain(row, figure)).or_default().push(row);
        }
    }
    domains
}

/// Each harness's native counter convention, as tapes names it.
pub(super) fn conventions(members: &[&SessionRow]) -> BTreeMap<String, Value> {
    members
        .iter()
        .filter_map(|row| {
            let convention = &row.measured.facts.as_ref()?.disjoint.as_ref()?.convention;
            Some((row.harness.clone(), json!(convention)))
        })
        .collect()
}

/// Each quantity retains its measurement and assignment gaps independently.
pub(super) fn totals(members: &[&SessionRow], withheld: &[String], scope: &str) -> Value {
    totals_for(members, withheld, scope, CostOutput::Json)
}

pub(super) fn totals_for(
    members: &[&SessionRow],
    withheld: &[String],
    scope: &str,
    output: CostOutput,
) -> Value {
    let keys: Vec<String> = members.iter().map(|row| row.key()).collect();
    let mut quantities = Vec::new();
    let harnesses: BTreeSet<&str> = members.iter().map(|row| row.harness.as_str()).collect();
    for figure in figures() {
        let domains = partitions(members, figure);
        let bases: BTreeSet<Option<&str>> = domains.keys().map(|(_, basis)| *basis).collect();
        let common_basis = (bases.len() == 1)
            .then(|| bases.first().copied().flatten())
            .flatten();
        let mut combined = base(figure, None, common_basis, scope, members);
        match figure {
            Figure::Native(category) if harnesses.len() > 1 && withheld.is_empty() => {
                let named = harnesses.iter().copied().collect::<Vec<_>>().join(", ");
                let (status, reason) = if category == "input" {
                    ("refused", format!("a raw input sum across harnesses ({named}) is refused: their input conventions differ"))
                } else {
                    ("withheld", format!("native {category} counters follow each harness's own convention ({named}); the disjoint categories add across harnesses"))
                };
                combined["status"] = json!(status);
                combined["reasons"] = json!([reason]);
                quantities.push(combined);
            }
            _ => quantities.push(quantity(
                combined,
                aggregate(members, withheld, figure, output),
            )),
        }
        if domains.len() > 1 {
            for ((harness, basis), partition) in &domains {
                let mut partition_base = base(figure, *harness, *basis, scope, partition);
                partition_base["partition"] = json!(true);
                quantities.push(quantity(
                    partition_base,
                    aggregate(partition, withheld, figure, output),
                ));
            }
        }
    }
    json!({"sessions": keys, "quantities": quantities, "identity": identity(members)})
}

/// Whether a figure's members are distinct sessions: the lineage groups
/// that may overlap, and the members whose lineage is unknown.
pub(super) fn identity(members: &[&SessionRow]) -> Value {
    let groups = identity_groups(members);
    let unknown: BTreeMap<String, Vec<String>> = members
        .iter()
        .filter_map(|row| {
            let reasons = row
                .measured
                .facts
                .as_ref()
                .and_then(|facts| facts.lineage.as_ref())
                .map(|lineage| lineage.unknown.clone())
                .unwrap_or_else(|| vec!["lineage is unavailable".to_string()]);
            (!reasons.is_empty()).then(|| (row.key(), reasons))
        })
        .collect();
    json!({
        "status": if groups.is_empty() && unknown.is_empty() { "complete" } else { "incomplete" },
        "groups": groups, "unknown": unknown,
    })
}

pub(super) fn base(
    figure: Figure,
    harness: Option<&str>,
    basis: Option<&str>,
    scope: &str,
    members: &[&SessionRow],
) -> Value {
    let mut base = match figure {
        Figure::Usd => {
            json!({"kind": USD_KIND, "unit": "USD", "pricing_basis": "unknown",
                "source": "harness recording", "precision": "currency sums rounded to ten fractional places; smaller nonzero values preserved", "scope": scope})
        }
        Figure::ListPrice => {
            let currency = members.iter().find_map(|row| {
                Some(
                    row.measured
                        .facts
                        .as_ref()?
                        .list_price
                        .as_ref()?
                        .currency
                        .clone(),
                )
            });
            let schema = members
                .iter()
                .find_map(|row| Some(row.measured.facts.as_ref()?.list_price.as_ref()?.schema))
                .unwrap_or(agent_tapes_core::pricing::PRICE_TABLE_SCHEMA);
            json!({"kind": LIST_KIND, "unit": currency, "schema": schema,
                "pricing_basis": "the price table's list price per million tokens of each disjoint category, by the model that served them",
                "source": "price table", "precision": "currency sums rounded to ten fractional places; smaller nonzero values preserved", "scope": scope})
        }
        Figure::Native(category) => json!({"kind": TOKEN_KIND, "unit": "tokens",
            "categories": "native", "category": category,
            "convention": "the harness's own counters; they add only within one harness",
            "conventions": conventions(members), "scope": scope}),
        Figure::Disjoint(category) => json!({"kind": TOKEN_KIND, "unit": "tokens",
            "categories": "disjoint", "category": category,
            "convention": "tapes' disjoint categories: uncached input, cache read, cache write by TTL, and output; reasoning is a subset of output; total sums the four",
            "conventions": conventions(members), "scope": scope}),
    };
    base["accounting_basis"] = json!(basis);
    if let Some(harness) = harness {
        base["harness"] = json!(harness);
    }
    base
}

pub(super) fn counter(counters: &CostCounters, category: &str) -> Option<u64> {
    match category {
        "input" => counters.input,
        "output" => counters.output,
        "reasoning" => counters.reasoning,
        "cache_read" => counters.cache_read,
        _ => counters.cache_write,
    }
}

pub(super) fn disjoint_amount(disjoint: &CostDisjoint, category: &str) -> Option<u64> {
    let writes = disjoint.cache_write.as_ref();
    match category {
        "uncached_input" => disjoint.uncached_input,
        "cache_read" => disjoint.cache_read,
        "cache_write" => writes.and_then(CostCacheWrites::total),
        "cache_write_5m" => writes.map(|writes| writes.ephemeral_5m),
        "cache_write_1h" => writes.map(|writes| writes.ephemeral_1h),
        "cache_write_ttl_unrecorded" => writes.map(|writes| writes.ttl_unrecorded),
        "output" => disjoint.output,
        "reasoning" => disjoint.reasoning,
        _ => [
            disjoint.uncached_input,
            disjoint.cache_read,
            writes.and_then(CostCacheWrites::total),
            disjoint.output,
        ]
        .into_iter()
        .try_fold(0u64, |sum, count| sum.checked_add(count?)),
    }
}

/// Why a session's figure is not a complete measurement of one quantity.
pub(super) fn figure_gaps(facts: &CostFacts, figure: Figure) -> Vec<String> {
    let Some(gaps) = &facts.quantity_gaps else {
        return vec!["quantity coverage was not retained".to_string()];
    };
    let of = |category: &str| gaps.get(category).into_iter().flatten().cloned();
    match figure {
        Figure::Usd => of("usd").collect(),
        Figure::ListPrice => match &facts.list_price {
            Some(price) => price.gaps.clone(),
            None => vec![NO_TABLE.to_string()],
        },
        Figure::Native(category) => of(category).collect(),
        Figure::Disjoint(category) => {
            let Some(disjoint) = &facts.disjoint else {
                return Vec::new();
            };
            let categories: &[&str] = match category {
                "total" => &["uncached_input", "cache_read", "cache_write", "output"],
                "cache_write_5m" | "cache_write_1h" | "cache_write_ttl_unrecorded" => {
                    &["cache_write"]
                }
                _ => std::slice::from_ref(&category),
            };
            let Some(gaps) = &disjoint.gaps else {
                return vec!["quantity coverage was not retained".to_string()];
            };
            let mut reasons: BTreeSet<String> = categories
                .iter()
                .flat_map(|category| gaps.get(*category).into_iter().flatten().cloned())
                .collect();
            if matches!(category, "cache_write_5m" | "cache_write_1h")
                && disjoint
                    .cache_write
                    .is_some_and(|writes| writes.ttl_unrecorded > 0)
            {
                reasons.insert(TTL_UNRECORDED.to_string());
            }
            reasons.into_iter().collect()
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Amount {
    Tokens(u64),
    Usd(f64),
}

impl Amount {
    fn add(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Tokens(left), Self::Tokens(right)) => left.checked_add(right).map(Self::Tokens),
            (Self::Usd(left), Self::Usd(right)) => {
                let sum = left + right;
                sum.is_finite().then_some(Self::Usd(sum))
            }
            _ => None,
        }
    }

    fn max(self, other: Self) -> Self {
        match (self, other) {
            (Self::Tokens(left), Self::Tokens(right)) => Self::Tokens(left.max(right)),
            (Self::Usd(left), Self::Usd(right)) => Self::Usd(left.max(right)),
            _ => unreachable!("one quantity has one unit"),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Tokens(count) => json!(count),
            Self::Usd(amount) => json!(round_amount(amount)),
        }
    }

    fn bound_json(self, upper: bool) -> Value {
        match self {
            Self::Usd(value) if value.abs() >= 1e-10 && (value * 1e10).is_finite() => {
                let scaled = value * 1e10;
                json!(if upper {
                    scaled.ceil() / 1e10
                } else {
                    scaled.floor() / 1e10
                })
            }
            _ => self.json(),
        }
    }
}

pub(super) fn sum_amounts(
    amounts: impl IntoIterator<Item = Amount>,
) -> std::result::Result<Option<Amount>, &'static str> {
    amounts
        .into_iter()
        .try_fold(None, |sum: Option<Amount>, amount| match sum {
            Some(sum) => sum
                .add(amount)
                .map(Some)
                .ok_or("quantity arithmetic overflowed"),
            None => Ok(Some(amount)),
        })
}

pub(super) fn recorded_amount(facts: &CostFacts, figure: Figure) -> Option<Amount> {
    match figure {
        Figure::Usd => facts.harness_estimate_usd.map(Amount::Usd),
        Figure::ListPrice => facts
            .list_price
            .as_ref()
            .and_then(|price| price.amount)
            .map(Amount::Usd),
        Figure::Native(category) => counter(&facts.counters, category).map(Amount::Tokens),
        Figure::Disjoint(category) => facts
            .disjoint
            .as_ref()
            .and_then(|disjoint| disjoint_amount(disjoint, category))
            .map(Amount::Tokens),
    }
}

/// The most a session's figure can be: the upper bound of a list price in
/// doubt, else its recorded amount.
pub(super) fn recorded_most(facts: &CostFacts, figure: Figure) -> Option<Amount> {
    match (figure, &facts.list_price) {
        (Figure::ListPrice, Some(price)) => price.at_most.or(price.amount).map(Amount::Usd),
        _ => recorded_amount(facts, figure),
    }
}

/// A reason a list price is priced between the least and the most it can
/// cost, which its bound accounts for.
pub(super) fn priced_in_doubt(reason: &str) -> bool {
    reason == TTL_UNRECORDED
        || reason == arc_reason(MeasurementReason::RequestTermsUnknown)
        || reason == arc_reason(MeasurementReason::BillingUnestablished)
}

pub(super) const OVERLAP_BASIS: &str =
    "sum of disjoint groups; each overlapping group is at least its largest member and at most its sum";

pub(super) const OVERLAP_PRICE_BASIS: &str = "sum of disjoint groups; each overlapping group is at least its largest member and at most its sum, each list price in doubt at the least and the most it can cost";

pub(super) const PRICE_BASIS: &str =
    "sum of the members' list prices, each in doubt at the least and the most it can cost";

/// What a quantity with no established amount lies between.
pub(super) struct Bounds {
    lower: Amount,
    upper: Amount,
    /// Whether they bound only the recorded amounts, not the whole figure.
    known_only: bool,
    basis: &'static str,
}

/// The status, amount, known subtotal, and reasons of one quantity.
pub(super) struct Aggregate {
    pub(super) status: &'static str,
    pub(super) amount: Option<Amount>,
    known: Option<Amount>,
    pub(super) reasons: Vec<String>,
    bounds: Option<Bounds>,
}

impl Aggregate {
    fn withheld(reasons: Vec<String>) -> Self {
        Self {
            status: "withheld",
            amount: None,
            known: None,
            reasons,
            bounds: None,
        }
    }
}

pub(super) fn aggregate(
    members: &[&SessionRow],
    withheld: &[String],
    figure: Figure,
    output: CostOutput,
) -> Aggregate {
    if !withheld.is_empty() {
        return Aggregate::withheld(withheld.to_vec());
    }
    if members.is_empty() {
        return Aggregate {
            bounds: None,
            status: "absent",
            amount: None,
            known: None,
            reasons: vec!["no bound session is assigned here".to_string()],
        };
    }
    let domains: Vec<Domain<'_>> = partitions(members, figure).into_keys().collect();
    if domains.len() > 1 {
        let separator = if output == CostOutput::Json { "/" } else { " " };
        let names = domains
            .iter()
            .map(|(harness, basis)| {
                let basis = basis.unwrap_or("unknown");
                harness.map_or(basis.to_string(), |harness| {
                    format!("{harness}{separator}{basis}")
                })
            })
            .collect::<Vec<_>>();
        return Aggregate::withheld(vec![match figure {
            Figure::Disjoint(_) | Figure::ListPrice => format!("incompatible accounting bases: {}; quantities are partitioned by accounting basis", names.join(", ")),
            _ => format!("incompatible accounting domains: {}; quantities are partitioned by harness and accounting basis", names.join(", ")),
        }]);
    }
    let mut amounts = Vec::new();
    let mut mosts = Vec::new();
    let mut missing = Vec::new();
    let mut gaps = BTreeSet::new();
    // Whether a member's list price is in doubt, and whether a reason
    // its range does not account for qualifies the figure.
    let mut ranged = false;
    let mut beyond_range = false;
    for row in members {
        match row.measured.facts.as_ref() {
            Some(facts) => {
                match recorded_amount(facts, figure) {
                    Some(amount) => amounts.push(amount),
                    None => missing.push(row.key()),
                }
                mosts.extend(recorded_most(facts, figure));
                ranged |= matches!(figure, Figure::ListPrice)
                    && facts
                        .list_price
                        .as_ref()
                        .is_some_and(|price| price.at_most.is_some());
                let figure_gaps = figure_gaps(facts, figure);
                beyond_range |= !facts.incomplete.is_empty()
                    || facts.basis.is_none()
                    || !figure_gaps.iter().all(|reason| priced_in_doubt(reason));
                for reason in &facts.incomplete {
                    gaps.insert(format!("{}: {reason}", row.key()));
                }
                for reason in figure_gaps {
                    gaps.insert(format!("{}: {reason}", row.key()));
                }
                if facts.basis.is_none() {
                    gaps.insert(format!("{}: accounting basis is unknown", row.key()));
                }
            }
            None => missing.push(row.key()),
        }
    }
    let (known, most) = match (sum_amounts(amounts), sum_amounts(mosts)) {
        (Ok(known), Ok(most)) => (known, most),
        (Err(reason), _) | (_, Err(reason)) => {
            return Aggregate::withheld(vec![reason.to_string()])
        }
    };
    let range = |known_only: bool| {
        known
            .zip(most)
            .filter(|_| ranged)
            .map(|(lower, upper)| Bounds {
                lower,
                upper,
                known_only,
                basis: PRICE_BASIS,
            })
    };
    let groups = identity_groups(members);
    if !groups.is_empty() {
        let mut lower_terms = Vec::new();
        let mut grouped = BTreeSet::new();
        for group in &groups {
            if let Some(largest) = members
                .iter()
                .filter(|row| group.contains(&row.key()))
                .filter_map(|row| {
                    row.measured
                        .facts
                        .as_ref()
                        .and_then(|facts| recorded_amount(facts, figure))
                })
                .reduce(Amount::max)
            {
                lower_terms.push(largest);
            }
            grouped.extend(group.iter().cloned());
        }
        lower_terms.extend(
            members
                .iter()
                .filter(|row| !grouped.contains(&row.key()))
                .filter_map(|row| {
                    row.measured
                        .facts
                        .as_ref()
                        .and_then(|facts| recorded_amount(facts, figure))
                }),
        );
        let lower = match sum_amounts(lower_terms) {
            Ok(lower) => lower,
            Err(reason) => return Aggregate::withheld(vec![reason.to_string()]),
        };
        let mut reasons = vec![format!(
            "incomplete identity: sessions may overlap in groups {}",
            serde_json::to_string(&groups).unwrap()
        )];
        reasons.extend(gaps.iter().cloned());
        if !missing.is_empty() {
            reasons.push(format!("no recorded amount for {}", missing.join(", ")));
        }
        return Aggregate {
            status: "withheld",
            amount: None,
            known: None,
            bounds: lower.zip(most).map(|(lower, upper)| Bounds {
                lower,
                upper,
                known_only: !missing.is_empty() || !gaps.is_empty(),
                basis: if ranged {
                    OVERLAP_PRICE_BASIS
                } else {
                    OVERLAP_BASIS
                },
            }),
            reasons,
        };
    }
    if !missing.is_empty() {
        let mut reasons = vec![format!("no recorded amount for {}", missing.join(", "))];
        reasons.extend(gaps);
        return Aggregate {
            bounds: range(true),
            status: "absent",
            amount: None,
            known,
            reasons,
        };
    }
    if !gaps.is_empty() {
        return Aggregate {
            bounds: range(beyond_range),
            status: "incomplete",
            amount: None,
            known,
            reasons: gaps.into_iter().collect(),
        };
    }
    Aggregate {
        bounds: None,
        status: "complete",
        amount: known,
        known: None,
        reasons: Vec::new(),
    }
}

pub(super) fn quantity(mut base: Value, aggregate: Aggregate) -> Value {
    if let Some(bounds) = aggregate.bounds {
        let known_only = bounds.known_only;
        let field = if known_only { "known_bound" } else { "bound" };
        base[field] = json!({"scope": if known_only { "known recorded amounts" } else { "whole figure" },
            "at_least": bounds.lower.bound_json(false), "at_most": bounds.upper.bound_json(true),
            "basis": bounds.basis});
    }
    base["status"] = json!(aggregate.status);
    if let Some(amount) = aggregate.amount {
        base["amount"] = amount.json();
    }
    if let Some(known) = aggregate.known {
        base["known_subtotal"] = known.json();
    }
    base["reasons"] = json!(aggregate.reasons);
    base
}

pub(super) fn measurement_reasons(facts: &CostFacts) -> Vec<String> {
    let mut reasons: BTreeSet<String> = facts.incomplete.iter().cloned().collect();
    match &facts.quantity_gaps {
        Some(gaps) => reasons.extend(gaps.values().flatten().cloned()),
        None => {
            reasons.insert("quantity coverage was not retained".to_string());
        }
    }
    reasons.into_iter().collect()
}

/// A figure as a view gives it: conserving, allocated beside it when the
/// view allocates, and with a participant's estimated parts beside it.
pub(super) struct Figures {
    pub(super) conserving: Value,
    pub(super) allocated: Option<Value>,
    pub(super) estimated: Option<Value>,
}

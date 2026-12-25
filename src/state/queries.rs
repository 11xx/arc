use super::*;

impl ChangeState {
    /// A declared review obligation with no audit answering it yet.
    ///
    /// The debt is what makes integration without an independent verdict
    /// honest rather than silent: it survives closure, and
    /// `arc query --debt` finds it once a reviewer is available again.
    /// Whether the declared debt still authorizes its recorded patchset.
    ///
    /// Only while it names the patchset that is about to ship. Any newer
    /// snapshot leaves the waiver behind exactly as it leaves an approval
    /// behind, so re-declaring is a deliberate act rather than a thing that
    /// happened once and never expired.
    pub fn eligible_dirty_tree_waiver(&self) -> Option<&DirtyTreeWaiver> {
        self.dirty_tree_waiver.as_ref().filter(|waiver| {
            self.privilege_scope.as_ref().is_none_or(|scope| {
                scope.permits(
                    &waiver.event_id,
                    &waiver.origin_replica_id,
                    crate::import_authorization::Role::Waiver,
                )
            })
        })
    }

    pub fn debt_waives_latest_patchset(&self) -> bool {
        let Some(debt) = &self.debt else {
            return false;
        };
        if debt.missing == Some(DebtMissing::FindingsDeferred) {
            return false;
        }
        let Some(declared_for) = debt.patchset_id.as_deref() else {
            return false;
        };
        self.privilege_scope.as_ref().is_none_or(|scope| {
            scope.permits(
                &debt.event_id,
                &debt.origin_replica_id,
                crate::import_authorization::Role::Waiver,
            )
        }) && self
            .latest_patchset()
            .is_some_and(|patchset| patchset.id == declared_for)
    }

    /// A review this change owes and nobody has recorded, by any route.
    ///
    /// Scoped to integrated changes because that is when the obligation is
    /// actionable: an audit reviews a revision that shipped, so a debt on an
    /// open change is a pending waiver rather than owed work. Queueing it
    /// earlier would offer a reviewer an item `arc audit` then refuses.
    /// The provisional approval still gating this change, if one is.
    ///
    /// One derivation, so the JSON flag, `arc query --provisional`, and the
    /// `check` advisory cannot disagree about the same obligation. Reading
    /// the *latest* verdict instead would do both wrong things at once: a
    /// later verdict of any kind would mask a provisional approval that still
    /// gates, and a provisional approval left behind by a new patchset would
    /// keep reporting an obligation that gates nothing.
    ///
    /// Independent of integration, unlike debt: a provisional approval
    /// is an open obligation the moment it is recorded, because the point is
    /// to see it before the merge rather than after.
    pub fn outstanding_provisional_approval(&self) -> Option<&VerdictEntry> {
        let latest = self.latest_patchset()?;
        // A sole authoritative approval must gate this patchset before its
        // review history can owe corroboration.
        self.latest_verdict().filter(|verdict| {
            verdict.verdict == Verdict::Approved && verdict.patchset_id == latest.id
        })?;
        let provisional = self
            .authoritative_verdict_history()
            .into_iter()
            .rev()
            .find(|verdict| {
                verdict.verdict == Verdict::Approved
                    && verdict.provisional.is_some()
                    && verdict.patchset_id == latest.id
            })?;
        (!self.corroborates(latest, provisional)).then_some(provisional)
    }

    pub fn provisional_approval_outstanding(&self) -> bool {
        self.outstanding_provisional_approval().is_some()
    }

    /// Whether anything since has supplied the corroboration a provisional
    /// approval was owed.
    ///
    /// Either a later unqualified approval of the same patchset or a later
    /// audit discharges it — the obligation is for a second judgment, not for
    /// one particular command to supply it. Both must come from somebody
    /// else: a reviewer confirming its own unproven verdict is the one thing
    /// that cannot be corroboration.
    fn corroborates(&self, patchset: &Patchset, provisional: &VerdictEntry) -> bool {
        let reviewer = provisional.effective_author();
        // Neither the reviewer being corroborated nor any contributor can
        // supply it. Excluding only the reviewer would let a contributor clear
        // the obligation by approving their own change.
        let independent = |author: &str, assumed: bool| {
            author != reviewer && patchset.contributor_match(author).is_none() && !assumed
        };
        let later_clean_approval = self.verdicts.iter().any(|verdict| {
            self.review_eligible(&verdict.event_id, &verdict.origin_replica_id)
                && verdict.created_at > provisional.created_at
                && verdict.verdict == Verdict::Approved
                && verdict.provisional.is_none()
                && verdict.patchset_id == provisional.patchset_id
                && independent(verdict.effective_author(), verdict.author_assumed())
        });
        let later_audit = self.audit_verdicts.iter().any(|audit| {
            self.review_eligible(&audit.event_id, &audit.origin_replica_id)
                && audit.created_at > provisional.created_at
                && independent(audit.effective_author(), audit.author_assumed())
        });
        later_clean_approval || later_audit
    }

    /// Whether a review is still owed: the change integrated and nothing
    /// eligible has answered the debt. Readiness and waivers read this; a
    /// presentation of where the debt stands reads [`Self::debt_standing`],
    /// because "not owed yet" is not "discharged".
    pub fn debt_outstanding(&self) -> bool {
        self.debt_standing() == Some(DebtStanding::Owed)
    }

    /// Where the held debt stands, `None` when there is no current obligation.
    pub fn debt_standing(&self) -> Option<DebtStanding> {
        let debt = self.debt.as_ref()?;
        let integrated = self
            .closure
            .as_ref()
            .is_some_and(|closure| closure.outcome == Closure::Integrated);
        Some(if !integrated {
            DebtStanding::Declared
        } else if self.debt_discharged(debt) {
            DebtStanding::Discharged
        } else {
            DebtStanding::Owed
        })
    }

    /// The patchset a debt is read against: the one about to ship while the
    /// change is open, and the one that did ship once it closed.
    pub fn debt_subject_patchset(&self) -> Option<&Patchset> {
        if !self.is_closed() {
            return self.latest_patchset();
        }
        self.closure_shipped_patchset()
    }

    /// The patchset a closed change shipped, read from the ledger.
    ///
    /// A closure that recorded its source names it exactly. A historical
    /// integrated closure recorded only the integrated commit, so the
    /// patchset is the one whose head that commit is, else the latest one
    /// recorded before the closure. A change that did not integrate shipped
    /// nothing.
    pub(crate) fn closure_shipped_patchset(&self) -> Option<&Patchset> {
        let closure = self.closure.as_ref()?;
        if let Some(shipped) = closure.source_patchset_id.as_deref() {
            return self
                .patchsets
                .iter()
                .find(|patchset| patchset.id == shipped);
        }
        if closure.outcome != Closure::Integrated {
            return None;
        }
        if let Some(integrated) = closure.integrated_commit.as_deref() {
            if let Some(patchset) = self
                .patchsets
                .iter()
                .find(|patchset| patchset.head == integrated)
            {
                return Some(patchset);
            }
        }
        self.patchsets
            .iter()
            .rev()
            .find(|patchset| patchset.created_at <= closure.created_at)
    }

    /// An unused waiver on an earlier draft stays in the event history. It
    /// does not enter the shipped obligation when the recorded authorizing
    /// approval is independent and eligible under the receiver's review rules.
    fn has_superseded_debt(&self) -> bool {
        // Structural replay has no authority to retire a declaration.
        if self.privilege_scope.is_none() {
            return false;
        }
        let (Some(debt), Some(closure)) = (self.debt.as_ref(), self.closure.as_ref()) else {
            return false;
        };
        let Some(declared_for) = debt.patchset_id.as_deref() else {
            return false;
        };
        if closure.outcome != Closure::Integrated || debt.event_id >= closure.event_id {
            return false;
        }
        let (Some(shipped), Some(basis)) = (
            self.closure_shipped_patchset()
                .filter(|patchset| patchset.id != declared_for),
            closure
                .authorization
                .as_ref()
                .filter(|basis| basis.audit_debt_event_id.is_none()),
        ) else {
            return false;
        };
        let Some(verdict_id) = basis.verdict_event_id.as_deref() else {
            return false;
        };
        let reviewed = basis
            .replayed_approval
            .as_ref()
            .map_or(Some(shipped), |replay| {
                self.patchsets
                    .iter()
                    .find(|patchset| patchset.id == replay.reviewed_patchset)
            });
        let Some(reviewed) = reviewed else {
            return false;
        };
        self.authoritative_verdict_history()
            .into_iter()
            .any(|verdict| {
                verdict.event_id == verdict_id
                    && verdict.event_id < closure.event_id
                    && verdict.patchset_id == reviewed.id
                    && verdict.verdict == Verdict::Approved
                    && !verdict.author_assumed()
                    && (!self.verdict_uses_assessed(verdict, self.review_clearance)
                        || self.verdict_clearance_gap(verdict).is_none())
                    && self
                        .authorship_match(
                            reviewed,
                            None,
                            verdict.effective_author(),
                            &verdict.judged_models(),
                        )
                        .is_none()
            })
    }

    /// The head a closed change is judged at, read from the ledger alone: the
    /// one its closure recorded, else its newest patchset's. `None` while the
    /// change is open, whose head is its branch.
    pub fn closed_head(&self) -> Option<&str> {
        let closure = self.closure.as_ref()?;
        closure.source_head.as_deref().or_else(|| {
            self.latest_patchset()
                .map(|patchset| patchset.head.as_str())
        })
    }

    /// What kind of deficit a debt declared now would carry, read off the
    /// ledger.
    ///
    /// A caller's declared kind always wins over this. Arc cannot tell a merge
    /// resolution from a repair — both are authored work on top of an approved
    /// patchset — so `merge-resolution-unread` is only ever asserted.
    pub fn derive_debt_missing(&self, subject: Option<&Patchset>) -> DebtMissing {
        if self.verdicts.is_empty() {
            return DebtMissing::NothingRead;
        }
        let Some(subject) = subject else {
            return DebtMissing::IndependentReview;
        };
        let read_it: Vec<&VerdictEntry> = self
            .verdicts
            .iter()
            .filter(|verdict| verdict.patchset_id == subject.id)
            .collect();
        if read_it.is_empty() {
            return DebtMissing::RepairUnread;
        }
        if read_it.iter().all(|verdict| {
            subject
                .contributor_match(verdict.effective_author())
                .is_some()
        }) {
            return DebtMissing::ContributorOnly;
        }
        DebtMissing::IndependentReview
    }

    /// Why `verdict` is a findings read under `review_clearance =
    /// "assessed"`, or `None` when it clears.
    pub fn verdict_clearance_gap(&self, verdict: &VerdictEntry) -> Option<FindingsReason> {
        self.read_clearance_gap(&Read::verdict(verdict))
    }

    pub fn verdict_ladder_clearance(&self, verdict: &VerdictEntry) -> Option<LadderClearance> {
        self.ladder_clearance(&Read::verdict(verdict))
    }

    pub fn verdict_uses_assessed(
        &self,
        verdict: &VerdictEntry,
        fallback: crate::policy::ReviewClearance,
    ) -> bool {
        self.read_uses_assessed(&Read::verdict(verdict), fallback)
    }

    pub fn has_assessed_clearance(&self) -> bool {
        self.review_clearance.is_assessed()
            || self
                .review_context
                .as_ref()
                .is_some_and(|context| context.registry(self.is_closed()).assessed() == Some(true))
    }

    pub fn set_review_context(&mut self, context: Option<crate::review_context::ReviewContext>) {
        self.review_context = context;
        self.settle_debt();
    }

    fn read_uses_assessed(
        &self,
        read: &Read<'_>,
        fallback: crate::policy::ReviewClearance,
    ) -> bool {
        fallback.is_assessed()
            || self.review_context.as_ref().is_some_and(|context| {
                context
                    .registry(crate::review_context::after_integration(
                        self,
                        read.event_id,
                        read.audit,
                    ))
                    .assessed()
                    == Some(true)
            })
    }

    fn read_clearance_gap(&self, read: &Read<'_>) -> Option<FindingsReason> {
        self.ladder_clearance(read)
            .map(|clearance| clearance.gap)
            .unwrap_or_else(|| clearance_gap(read.author, read.model))
    }

    fn ladder_clearance(&self, read: &Read<'_>) -> Option<LadderClearance> {
        let context = self.review_context.as_ref()?;
        let source = context.registry(crate::review_context::after_integration(
            self,
            read.event_id,
            read.audit,
        ));
        let assessed = source.assessed()?;
        if !assessed {
            return None;
        }
        let judgment = context.judgments.get(read.event_id);
        let gap = if !self.review_eligible(read.event_id, read.origin) {
            Some(FindingsReason::Ladder {
                code: "review-authority-unavailable",
                message: "read has no receiver review authority".into(),
            })
        } else if read.author_assumed {
            Some(FindingsReason::Ladder {
                code: "reader-identity-unestablished",
                message: "reader identity was assumed rather than declared".into(),
            })
        } else {
            match judgment {
                Some(judgment) if judgment.clears == Some(true) => None,
                Some(judgment) => Some(FindingsReason::Ladder {
                    code: judgment.reason.unwrap_or("not-established"),
                    message: judgment
                        .details
                        .iter()
                        .chain(&judgment.conservative_bounds)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("; "),
                }),
                None => Some(FindingsReason::Ladder {
                    code: "not-established",
                    message: "ladder judgment not established for the read".into(),
                }),
            }
        };
        Some(LadderClearance { gap })
    }

    /// The approval of `subject` that, under `review_clearance =
    /// "assessed"`, finds without clearing, as the `ineligible-review` record
    /// a debt declared for it names: the sole approving verdict tip on
    /// `subject` when it does not clear, else, with no verdict tip on
    /// `subject`, the newest external approval of its head.
    pub fn findings_approval(&self, subject: &Patchset) -> Option<IneligibleRead> {
        let tips = self.eligible_verdict_tips();
        let on_subject: Vec<_> = tips
            .iter()
            .filter(|verdict| verdict.patchset_id == subject.id)
            .collect();
        if let [verdict] = on_subject.as_slice() {
            if verdict.verdict != Verdict::Approved {
                return None;
            }
            let why = self.verdict_clearance_gap(verdict)?;
            return Some(IneligibleRead {
                read: verdict.event_id.clone(),
                qualifiers: why.qualifiers(),
                findings: Some(why.as_str().to_string()),
            });
        }
        if !on_subject.is_empty() {
            return None;
        }
        self.external_verdicts
            .iter()
            .rev()
            .find(|external| {
                external.verdict == crate::model::ExternalVerdict::Approved
                    && (external.revision == subject.head
                        || external.revision == subject.approved_head)
            })
            .map(|external| IneligibleRead {
                read: external.event_id.clone(),
                qualifiers: Vec::new(),
                findings: Some("not-established".into()),
            })
    }

    /// Every verdict recorded on one patchset, at the coordinates it was cast
    /// at.
    pub fn debt_coverage_for(&self, subject: &Patchset) -> Vec<DebtCoverage> {
        self.verdicts
            .iter()
            .filter(|verdict| verdict.patchset_id == subject.id)
            .map(|verdict| {
                DebtCoverage::new(
                    verdict.effective_author().to_string(),
                    verdict.model.clone(),
                    verdict.session.clone(),
                )
            })
            .collect()
    }

    /// The coordinate the ledger credits to `actor` in an authoring record at
    /// or before `subject`. A later authoring record belongs to a later
    /// patchset, and planning, opening and other ceremony name no authorship,
    /// so neither can rewrite what this patchset recorded. A record that
    /// names no model establishes no coordinate and does not erase one an
    /// earlier record named.
    fn recorded_authoring_identity(&self, subject: &Patchset, actor: &str) -> Option<DebtIdentity> {
        let end = self
            .patchsets
            .iter()
            .position(|patchset| patchset.id == subject.id)
            .map_or(0, |index| index + 1);
        self.authoring_identity_before(end, actor)
    }

    /// The newest coordinate among the records before `end` that credits
    /// `actor` with authorship. Retained author evidence credits its coordinates, a
    /// declared contributor set credits its members, an `--on-behalf-of`
    /// subject credits itself, and an ordinary snapshot credits its recorder.
    /// A record that only replayed or recorded somebody else's work credits
    /// nothing, and one that names no model establishes no coordinate and does
    /// not erase one an earlier record named.
    fn authoring_identity_before(&self, end: usize, actor: &str) -> Option<DebtIdentity> {
        let mut established = None;
        for record in &self.patchsets[..end] {
            let coordinate = if let Some(inherited) = record
                .inherited_authors
                .iter()
                .find(|identity| actor == identity.actor || actor == identity.effective_actor())
            {
                inherited.clone()
            } else if !record.contributors.is_empty() {
                if !record
                    .contributors
                    .iter()
                    .any(|contributor| contributor == actor)
                {
                    continue;
                }
                if actor == record.actor {
                    record.recorded_coordinate()
                } else {
                    established
                        .clone()
                        .unwrap_or_else(|| identity_from_role_value(actor))
                }
            } else if let Some(subject) = record.on_behalf_of.as_deref() {
                if subject != actor {
                    continue;
                }
                if actor == record.actor {
                    record.recorded_coordinate()
                } else {
                    established
                        .clone()
                        .unwrap_or_else(|| identity_from_role_value(actor))
                }
            } else if actor == record.actor {
                record.recorded_coordinate()
            } else {
                continue;
            };
            if coordinate.model.is_some() {
                established = Some(coordinate);
            }
        }
        established
    }

    /// The identity a patchset's implementer is credited with: the coordinate
    /// retained for that contributor, its recorded contributor set
    /// when one was declared, its subject when one was named, else the session
    /// that recorded it.
    pub(crate) fn implementer_identity(&self, subject: &Patchset) -> DebtIdentity {
        if !subject.contributors.is_empty() {
            let contributor = subject
                .on_behalf_of
                .as_deref()
                .filter(|named| subject.contributors.iter().any(|value| value == named))
                .unwrap_or(&subject.contributors[0]);
            return self.contributor_identity(subject, contributor);
        }
        if let Some(inherited) = subject.inherited_authors.first() {
            return inherited.clone();
        }
        let Some(named) = subject.on_behalf_of.as_deref() else {
            return DebtIdentity::new(
                subject.actor.clone(),
                None,
                subject.harness.clone(),
                subject.model.clone(),
                subject.session.clone(),
            );
        };
        let parsed = identity_from_role_value(named);
        let mut identity = if named == subject.actor {
            subject.recorded_coordinate()
        } else {
            self.recorded_authoring_identity(subject, named)
                .unwrap_or(parsed)
        };
        if identity.model.is_none() {
            if let Some(parsed) = identity_from_role_value(named).model {
                identity.model = Some(parsed);
            }
        }
        identity
    }

    /// The coordinate the ledger holds for one contributor of `patchset`: a
    /// retained author coordinate when it names that contributor, this
    /// patchset's own coordinate when it names its recorder, else the
    /// coordinate that contributor's authoring record at or before this
    /// patchset names.
    fn contributor_identity(&self, patchset: &Patchset, contributor: &str) -> DebtIdentity {
        if let Some(inherited) = patchset.inherited_authors.iter().find(|identity| {
            contributor == identity.actor || contributor == identity.effective_actor()
        }) {
            return inherited.clone();
        }
        if contributor == patchset.actor {
            return patchset.recorded_coordinate();
        }
        self.recorded_authoring_identity(patchset, contributor)
            .unwrap_or_else(|| identity_from_role_value(contributor))
    }

    /// The coordinate of every author `patchset` names: one per member of a
    /// declared contributor set, else its effective author.
    pub(crate) fn authoring_coordinates(&self, patchset: &Patchset) -> Vec<DebtIdentity> {
        if patchset.contributors.is_empty() {
            return vec![self.implementer_identity(patchset)];
        }
        patchset
            .contributors
            .iter()
            .map(|contributor| self.contributor_identity(patchset, contributor))
            .collect()
    }

    /// Who set the contract one patchset answered, who answered it, who
    /// recorded it for its implementer, and who integrated it.
    ///
    /// `trailer_implementers` is what the range's commits name, or `None`
    /// when no one read them. It is a projection kept for comparison, never
    /// the source of a role.
    pub fn debt_production_for(
        &self,
        subject: &Patchset,
        trailer_implementers: Option<Vec<String>>,
    ) -> DebtProduction {
        let brief = self.brief_for(subject);
        let planner = brief
            .and_then(|brief| brief.plan_source.as_ref())
            .and_then(|source| source.planners.first())
            .map(identity_from_planner)
            .or_else(|| {
                self.contribution_roles
                    .get("Planned-by")
                    .and_then(|values| values.first())
                    .map(|value| identity_from_role_value(value))
            })
            .or_else(|| {
                brief.map(|brief| {
                    DebtIdentity::new(
                        brief.actor.clone(),
                        brief.on_behalf_of.clone(),
                        brief.harness.clone(),
                        brief.model.clone(),
                        brief.session.clone(),
                    )
                })
            });
        let implementer = self.implementer_identity(subject);
        let orchestrator = if subject.on_behalf_of.is_some() {
            Some(DebtIdentity::new(
                subject.actor.clone(),
                None,
                subject.harness.clone(),
                subject.model.clone(),
                subject.session.clone(),
            ))
        } else {
            self.contribution_roles
                .get("Orchestrated-by")
                .and_then(|values| values.first())
                .map(|value| identity_from_role_value(value))
        };
        let integrator = self
            .closure
            .as_ref()
            .and_then(|closure| closure.integrator.clone());
        let following_brief = planner
            .as_ref()
            .is_some_and(|planner| planner.effective_actor() != implementer.effective_actor());
        DebtProduction {
            planner,
            brief_version: subject.brief_version,
            implementer,
            orchestrator,
            integrator,
            trailer_implementers,
            following_brief,
        }
    }

    /// Every identity the ledger credits with authoring `patchset`: its
    /// recorded contributor set or effective author, and the production
    /// record's implementer when that identity is not excluded by an explicit
    /// contributor set. A production record supplies the only authorship a
    /// debt can compare against; without one the patchset's own identity is
    /// the ledger's whole answer.
    pub fn authoring_identities(
        &self,
        patchset: &Patchset,
        production: Option<&DebtProduction>,
    ) -> Vec<DebtIdentity> {
        let mut identities = Vec::new();
        if let Some(production) = production {
            let implementer = &production.implementer;
            let declared = patchset.contributors.is_empty()
                || patchset.contributors.iter().any(|contributor| {
                    contributor == &implementer.actor
                        || contributor == implementer.effective_actor()
                });
            if declared {
                identities.push(implementer.clone());
            }
        }
        if patchset.contributors.is_empty() {
            identities.push(self.implementer_identity(patchset));
        } else {
            for contributor in &patchset.contributors {
                // A retained author coordinate is the one the ledger
                // observed, model included. Looking the actor up across the
                // whole change instead would see the replayer's later model
                // and lose the recorded one.
                identities.push(self.contributor_identity(patchset, contributor));
            }
        }
        let mut unique = Vec::new();
        for identity in identities {
            if !unique.contains(&identity) {
                unique.push(identity);
            }
        }
        unique
    }

    /// How an approving read under `actor`, judged under each of `models`,
    /// is authorship of `patchset`, when it is: the author it names, and the
    /// observed model that named it when the recorded one did not.
    /// Authorship refuses; planning, orchestrating and integrating somebody
    /// else's work do not.
    ///
    /// Only ledger identities decide this. A model the ledger did not record
    /// for an author is not established by commit text, so a read is judged
    /// by the actor, session, harness and model the ledger holds.
    pub fn authorship_match(
        &self,
        patchset: &Patchset,
        production: Option<&DebtProduction>,
        actor: &str,
        models: &[crate::model::ReaderModel],
    ) -> Option<Authorship> {
        let identities = self.authoring_identities(patchset, production);
        if let Some(identity) = identities
            .iter()
            .find(|identity| identity.effective_actor() == actor)
        {
            return Some(Authorship {
                identity: identity.effective_actor().to_string(),
                observed: None,
            });
        }
        for reader in models {
            if let Some(identity) = identities
                .iter()
                .find(|identity| identity_names(identity, actor, &[reader.model.as_str()]))
            {
                return Some(Authorship {
                    identity: identity.effective_actor().to_string(),
                    observed: reader.declared.is_some().then(|| reader.clone()),
                });
            }
        }
        None
    }

    /// The authoring model coordinates an independence warning can name, as
    /// the ledger records them. Declared commit text is not among them.
    pub fn authoring_model_values(
        &self,
        patchset: &Patchset,
        production: Option<&DebtProduction>,
    ) -> Vec<String> {
        let mut values = Vec::new();
        for identity in self.authoring_identities(patchset, production) {
            if let Some(model) = identity.model.as_deref() {
                let value = match identity.harness.as_deref() {
                    Some(harness) => format!("{harness}:{model}"),
                    None => model.to_string(),
                };
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
        values
    }

    /// The non-authoring roles `actor` held on `subject`, as the ledger names
    /// them. Authorship is answered separately and refuses; these roles only
    /// make the read dirty context.
    pub fn held_review_roles(
        &self,
        subject: &Patchset,
        actor: &str,
        models: &[&str],
    ) -> Vec<crate::model::ReviewRole> {
        let mut roles = std::collections::BTreeSet::new();
        let names = |identity: &DebtIdentity| identity_names(identity, actor, models);
        let mut planners: Vec<DebtIdentity> = Vec::new();
        if let Some(source) = self
            .brief_for(subject)
            .and_then(|brief| brief.plan_source.as_ref())
        {
            planners.extend(source.planners.iter().map(identity_from_planner));
        }
        if let Some(values) = self.contribution_roles.get("Planned-by") {
            planners.extend(values.iter().map(|value| identity_from_role_value(value)));
        }
        if let Some(planner) = self.debt_production_for(subject, None).planner {
            planners.push(planner);
        }
        if planners.iter().any(names) {
            roles.insert(crate::model::ReviewRole::Planner);
        }
        let production = self.debt_production_for(subject, None);
        let mut orchestrators: Vec<DebtIdentity> = production.orchestrator.into_iter().collect();
        if let Some(values) = self.contribution_roles.get("Orchestrated-by") {
            orchestrators.extend(values.iter().map(|value| identity_from_role_value(value)));
        }
        if orchestrators.iter().any(names) {
            roles.insert(crate::model::ReviewRole::Orchestrator);
        }
        crate::model::ReviewRole::normalized(roles)
    }

    /// Any independent verdict on the revision that shipped, recorded after
    /// the debt was declared, discharges it — whichever command emitted it.
    ///
    /// The debt records that no verdict existed, not that one particular
    /// command must supply it. Requiring `arc audit` specifically left an
    /// operator who reviewed *before* merging with no honest move: leave a
    /// debt standing for a review that happened, or file a post-integration
    /// audit that did not. The verdict's outcome, and anything it found, live
    /// in the verdict and its findings rather than in the debt.
    fn debt_discharged(&self, debt: &Debt) -> bool {
        self.debt_discharge(debt).is_some()
    }

    /// Settle what the ledger says of the held debt once every event is in:
    /// what discharged it, and for an `ineligible-review` debt the read it
    /// names and the audits since that left it open.
    pub(crate) fn settle_debt(&mut self) {
        if let Some(debt) = self.superseded_debt.take() {
            self.debt = Some(*debt);
        }
        if self.has_superseded_debt() {
            self.superseded_debt = self.debt.take().map(Box::new);
            return;
        }
        let Some(debt) = self.debt.clone() else {
            return;
        };
        let discharged_by = self.debt_discharge(&debt);
        let standing = self.debt_standing().expect("held debt");
        let findings_reads = self.findings_reads(&debt);
        let partial_coverage = self.partial_coverage(&debt);
        let discharge_extent = discharged_by
            .as_ref()
            .and_then(|(event_id, _)| self.discharge_extent(&debt, event_id));
        let read = debt.ineligible.as_ref().map(|read| {
            let reviewer = self
                .verdicts
                .iter()
                .find(|verdict| verdict.event_id == read.record.read)
                .map(|verdict| (verdict.effective_author(), verdict.model.clone()))
                .or_else(|| {
                    self.audit_verdicts
                        .iter()
                        .find(|audit| audit.event_id == read.record.read)
                        .map(|audit| (audit.effective_author(), audit.model.clone()))
                });
            let cleared = discharged_by.as_ref().map(|(id, _)| id.as_str());
            DebtRead {
                record: read.record.clone(),
                reviewer: reviewer
                    .as_ref()
                    .map(|(reviewer, _)| reviewer.to_string())
                    .or_else(|| read.reviewer.clone()),
                reviewer_model: reviewer
                    .and_then(|(_, model)| model)
                    .or_else(|| read.reviewer_model.clone()),
                later_reads: self
                    .audit_verdicts
                    .iter()
                    .filter(|audit| {
                        audit.created_at >= debt.declared_at
                            && Some(audit.event_id.as_str()) != cleared
                    })
                    .map(|audit| LaterRead {
                        event_id: audit.event_id.clone(),
                        reviewer: audit.effective_author().to_string(),
                        model: audit.model.clone(),
                        model_recorded: (!crate::coordinate::model_recorded(
                            audit.model.as_deref(),
                            audit.session.as_deref(),
                        ))
                        .then_some(false),
                        session: audit.session.clone(),
                    })
                    .collect(),
            }
        });
        let integrator = self
            .closure
            .as_ref()
            .and_then(|closure| closure.integrator.clone());
        let importance = self.compute_debt_importance();
        let current = self.debt.as_mut().expect("held debt");
        if let (Some(production), Some(integrator)) = (current.production.as_mut(), integrator) {
            production.integrator = Some(integrator);
        }
        current.findings_reads = findings_reads;
        current.partial_coverage = partial_coverage;
        current.discharge_extent = discharge_extent;
        current.discharged_by_event_id = discharged_by.as_ref().map(|(id, _)| id.clone());
        current.discharged_by = discharged_by.map(|(_, coverage)| coverage);
        current.ineligible = read;
        current.standing = standing;
        current.importance = importance;
    }

    /// Compute the effective importance rank from ledger facts alone: the
    /// latest explicit declaration (if any) combined with ledger-recorded
    /// danger facts. A project-declared `[danger]` path (`declared-path`)
    /// defaults undeclared debt to `high` and yields to an explicit
    /// declaration while retaining danger provenance; `--dangerous`
    /// (`escalated`) holds a hard `high` floor.
    pub(crate) fn compute_debt_importance(&self) -> DebtImportanceView {
        let declared = self.debt_importance_history.last().cloned();
        let recorded_danger = self
            .closure
            .as_ref()
            .and_then(|closure| closure.authorization.as_ref())
            .and_then(|auth| auth.danger.as_ref());
        let danger = match recorded_danger {
            Some(scope) if scope.rule == DangerRule::Escalated => Some(DebtImportanceDanger {
                rule: DangerRule::Escalated,
                paths: Vec::new(),
            }),
            Some(scope) if scope.rule == DangerRule::DeclaredPath => Some(DebtImportanceDanger {
                rule: DangerRule::DeclaredPath,
                paths: scope.paths.clone(),
            }),
            _ if self.dangerous => Some(DebtImportanceDanger {
                rule: DangerRule::Escalated,
                paths: Vec::new(),
            }),
            _ => None,
        };
        let (rank, source) = match (declared.as_ref().map(|entry| entry.rank), danger.as_ref()) {
            (Some(rank), Some(d)) if d.rule == DangerRule::Escalated => {
                let effective = rank.higher(DebtImportance::High);
                if effective == rank {
                    (effective, DebtImportanceSource::Declared)
                } else {
                    (effective, DebtImportanceSource::Danger)
                }
            }
            (Some(rank), Some(_)) => (rank, DebtImportanceSource::Declared),
            (None, Some(_)) => (DebtImportance::High, DebtImportanceSource::Danger),
            (Some(rank), None) => (rank, DebtImportanceSource::Declared),
            (None, None) => (DebtImportance::Normal, DebtImportanceSource::Default),
        };
        DebtImportanceView {
            rank,
            source,
            declared,
            danger,
        }
    }

    /// The verdict or audit that discharges `debt`: the first audit, else the
    /// first verdict on the shipped patchset, that [`DischargeBar`] does not
    /// bar. A `replayed-unread` debt owes a read of the context its patchset
    /// landed in, which only an audit of the integrated revision gives; a
    /// verdict on the patchset read the edit alone. The returned model is
    /// copied from that event and is never inferred.
    pub(super) fn debt_discharge(&self, debt: &Debt) -> Option<(String, DebtCoverage)> {
        // Only a range with no ledger record at all has no authorship to
        // compare a reader against, and nothing discharges its debt.
        let shipped = self.closure_shipped_patchset()?;
        if let Some(audit) = self.audit_verdicts.iter().find(|audit| {
            self.discharge_bar(debt, shipped, &Read::audit(audit))
                .is_none()
        }) {
            return Some((
                audit.event_id.clone(),
                DebtCoverage::new(
                    audit.effective_author().to_string(),
                    audit.model.clone(),
                    audit.session.clone(),
                ),
            ));
        }
        if matches!(
            debt.missing,
            Some(DebtMissing::ReplayedUnread | DebtMissing::FindingsDeferred)
        ) {
            return None;
        }
        // A verdict on an earlier draft judged something else.
        self.verdicts
            .iter()
            .filter(|verdict| verdict.patchset_id == shipped.id)
            .find(|verdict| {
                self.discharge_bar(debt, shipped, &Read::verdict(verdict))
                    .is_none()
            })
            .map(|verdict| {
                (
                    verdict.event_id.clone(),
                    DebtCoverage::new(
                        verdict.effective_author().to_string(),
                        verdict.model.clone(),
                        verdict.session.clone(),
                    ),
                )
            })
    }

    /// The read that would discharge the held debt were `review_clearance`
    /// absent, when the key is in force and the debt is owed under it.
    pub fn discharged_without_clearance(&self) -> Option<String> {
        if !self.has_assessed_clearance() {
            return None;
        }
        let debt = self.debt.as_ref()?;
        if debt.standing != DebtStanding::Owed {
            return None;
        }
        let mut legacy = self.clone();
        legacy.review_clearance = crate::policy::ReviewClearance::Legacy;
        legacy.review_context = None;
        legacy.debt_discharge(debt).map(|(event_id, _)| event_id)
    }

    /// The audits, then the verdicts on the shipped patchset, that `debt`
    /// bars only because they find without clearing.
    fn findings_reads(&self, debt: &Debt) -> Vec<FindingsRead> {
        let Some(shipped) = self.closure_shipped_patchset() else {
            return Vec::new();
        };
        let audits = self
            .audit_verdicts
            .iter()
            .map(|audit| ("audit", Read::audit(audit)));
        let verdicts = self
            .verdicts
            .iter()
            .filter(|verdict| verdict.patchset_id == shipped.id)
            .filter(|_| {
                !matches!(
                    debt.missing,
                    Some(DebtMissing::ReplayedUnread | DebtMissing::FindingsDeferred)
                )
            })
            .map(|verdict| ("verdict", Read::verdict(verdict)));
        audits
            .chain(verdicts)
            .filter_map(
                |(source, read)| match self.discharge_bar(debt, shipped, &read) {
                    Some(DischargeBar::FindingsRead(why)) => Some(FindingsRead {
                        kind: "findings",
                        event_id: read.event_id.to_string(),
                        source,
                        verdict: read.verdict,
                        reviewer: read.author.to_string(),
                        model: read.model.map(str::to_string),
                        reason: why.as_str(),
                        qualifiers: why.qualifiers(),
                        remedy: why.remedy(),
                    }),
                    _ => None,
                },
            )
            .collect()
    }

    /// The audits, then the verdicts on the shipped patchset, that `debt`
    /// bars only because their extent does not cover it. Each is listed on
    /// its own: several partial reads never combine into coverage.
    fn partial_coverage(&self, debt: &Debt) -> Vec<PartialCoverage> {
        let Some(shipped) = self.closure_shipped_patchset() else {
            return Vec::new();
        };
        let audits = self
            .audit_verdicts
            .iter()
            .map(|audit| ("audit", Read::audit(audit)));
        let verdicts = self
            .verdicts
            .iter()
            .filter(|verdict| verdict.patchset_id == shipped.id)
            .map(|verdict| ("verdict", Read::verdict(verdict)));
        audits
            .chain(verdicts)
            .filter_map(
                |(source, read)| match self.discharge_bar(debt, shipped, &read) {
                    Some(DischargeBar::ExtentUncovered(gap)) => Some(PartialCoverage {
                        kind: "partial",
                        event_id: read.event_id.to_string(),
                        source,
                        verdict: read.verdict,
                        reviewer: read.author.to_string(),
                        model: read.model.map(str::to_string),
                        extent: read.extent.cloned(),
                        reason: gap.as_str(),
                        paths: gap.paths().to_vec(),
                    }),
                    _ => None,
                },
            )
            .collect()
    }

    /// Whether `read` covers what `debt` requires: the debt's extent, else
    /// the whole [`extent_subject`](Self::extent_subject).
    fn coverage_of(
        &self,
        debt: &Debt,
        read: Option<&crate::extent::Extent>,
    ) -> crate::extent::Coverage {
        self.coverage_against(debt.extent.as_ref(), read)
    }

    /// Whether `read` covers an obligation naming `required`, else the
    /// whole [`extent_subject`](Self::extent_subject).
    fn coverage_against(
        &self,
        required: Option<&crate::extent::Extent>,
        read: Option<&crate::extent::Extent>,
    ) -> crate::extent::Coverage {
        let obligation = match (required, self.extent_subject()) {
            (Some(extent), _) => crate::extent::Obligation::Extent(extent),
            (None, Some((base, revision))) => {
                crate::extent::Obligation::Unestablished { base, revision }
            }
            // A replayed obligation whose landed range was not recorded has
            // no subject a stated extent could cover.
            (None, None) if read.is_some() => {
                return crate::extent::Coverage::Gap(crate::extent::CoverageGap::Revision)
            }
            (None, None) => return crate::extent::Coverage::NotEstablished,
        };
        crate::extent::covers(read, obligation)
    }

    /// The range an extent is resolved against, as `(base, revision)`: what
    /// shipped. For a member landed by replay that is the range it landed
    /// as, from the composed parent to the integrated revision, the commits
    /// the target holds and the context a `replayed-unread` obligation owes
    /// a read of; for any other change, the shipped patchset's (the latest
    /// one while it is open). `None` when there is no such range.
    pub fn extent_subject(&self) -> Option<(&str, &str)> {
        if let Some(replayed) = self.debt.as_ref().and_then(|debt| debt.replayed.as_ref()) {
            let closure = self.closure.as_ref()?;
            let base = closure.range_base.as_deref().unwrap_or(&replayed.parent);
            return Some((base, closure.integrated_commit.as_deref()?));
        }
        if let Some(landed) = self.replayed_range() {
            return Some(landed);
        }
        self.debt_subject_patchset()
            .map(|patchset| (patchset.base.as_str(), patchset.head.as_str()))
    }

    /// [`landed_range`](Self::landed_range) for a member landed by replay:
    /// one whose integrated revision is not the source head it shipped.
    pub(crate) fn replayed_range(&self) -> Option<(&str, &str)> {
        let closure = self.closure.as_ref()?;
        self.landed_range()
            .filter(|(_, revision)| closure.source_head.as_deref() != Some(revision))
    }

    /// The range a change closed by a landing occupies on its target, as
    /// `(base, revision)`: `range_base..integrated_commit`, which for a
    /// member landed by replay is the commits it landed as rather than its
    /// patchset's. `None` for any other change, whose shipped patchset's
    /// `base..head` is that range.
    pub fn landed_range(&self) -> Option<(&str, &str)> {
        let closure = self.closure.as_ref()?;
        closure.landing.as_ref()?;
        Some((
            closure.range_base.as_deref()?,
            closure.integrated_commit.as_deref()?,
        ))
    }

    /// Whether the read `event_id` discharges `debt` by an extent that
    /// covers it, or where neither side established an extent.
    fn discharge_extent(&self, debt: &Debt, event_id: &str) -> Option<&'static str> {
        let extent = self
            .audit_verdicts
            .iter()
            .find(|audit| audit.event_id == event_id)
            .and_then(|audit| audit.extent.as_ref());
        match self.coverage_of(debt, extent) {
            crate::extent::Coverage::Covered => Some("covered"),
            crate::extent::Coverage::NotEstablished => Some("not-established"),
            crate::extent::Coverage::Gap(_) => None,
        }
    }

    /// Why the audit `event_id` leaves the held debt owed, or `None` when it
    /// discharges it or there is no such audit or debt.
    pub fn audit_discharge_bar(&self, event_id: &str) -> Option<DischargeBar> {
        let debt = self.debt.as_ref()?;
        let audit = self
            .audit_verdicts
            .iter()
            .find(|audit| audit.event_id == event_id)?;
        let Some(shipped) = self.closure_shipped_patchset() else {
            return Some(DischargeBar::NoAuthorshipRecord);
        };
        self.discharge_bar(debt, shipped, &Read::audit(audit))
    }

    /// Why `read` does not discharge `debt` on the work `shipped` carries.
    /// The first bar that applies is the one named; whether the read covers
    /// the obligation's extent is asked last, of a read that otherwise
    /// discharges it.
    fn discharge_bar(
        &self,
        debt: &Debt,
        shipped: &Patchset,
        read: &Read<'_>,
    ) -> Option<DischargeBar> {
        self.reader_bar(debt, shipped, read)
            .or_else(|| match self.coverage_of(debt, read.extent) {
                crate::extent::Coverage::Covered | crate::extent::Coverage::NotEstablished => None,
                crate::extent::Coverage::Gap(gap) => Some(DischargeBar::ExtentUncovered(gap)),
            })
    }

    /// Why `read`, by who read it and when, does not discharge `debt`.
    fn reader_bar(&self, debt: &Debt, shipped: &Patchset, read: &Read<'_>) -> Option<DischargeBar> {
        if !self.review_eligible(read.event_id, read.origin) {
            return Some(DischargeBar::NoReviewAuthority);
        }
        if read.created_at < debt.declared_at {
            return Some(DischargeBar::BeforeDeclaration);
        }
        if read.verdict == Verdict::CommentOnly {
            return Some(DischargeBar::CommentOnly);
        }
        self.judged_bar(
            debt.production.as_ref(),
            shipped,
            read,
            self.review_clearance,
        )
    }

    /// Whether the named read meets the destination's clearance, independence and coverage rules.
    pub fn read_would_clear(
        &self,
        event_id: &str,
        shipped: &Patchset,
        production: Option<&DebtProduction>,
        extent: Option<&crate::extent::Extent>,
        clearance: crate::policy::ReviewClearance,
    ) -> bool {
        let read = self
            .verdicts
            .iter()
            .find(|verdict| verdict.event_id == event_id)
            .map(Read::verdict)
            .or_else(|| {
                self.audit_verdicts
                    .iter()
                    .find(|audit| audit.event_id == event_id)
                    .map(Read::audit)
            });
        let Some(read) = read else {
            return false;
        };
        self.review_eligible(read.event_id, read.origin)
            && read.verdict != Verdict::CommentOnly
            && self
                .judged_bar(production, shipped, &read, clearance)
                .is_none()
            && !matches!(
                self.coverage_against(extent, read.extent),
                crate::extent::Coverage::Gap(_)
            )
    }

    /// Why the reader cannot discharge a debt under the destination policy.
    fn judged_bar(
        &self,
        production: Option<&DebtProduction>,
        shipped: &Patchset,
        read: &Read<'_>,
        clearance: crate::policy::ReviewClearance,
    ) -> Option<DischargeBar> {
        let tiebreak = crate::review_independence::tiebreak(
            self,
            shipped,
            production,
            &crate::review_independence::Reader {
                actor: read.author,
                target: read.tiebreak_target,
                assumed: read.author_assumed,
                session: read.session,
                model: read.model,
                observed: read.observed,
                at: read.created_at,
                after_integration: crate::review_context::after_integration(
                    self,
                    read.event_id,
                    read.audit,
                ),
            },
            read.tiebreak_reviewer
                .map(std::slice::from_ref)
                .unwrap_or_default(),
        )
        .is_some();
        let models = if tiebreak { &[][..] } else { &read.judged };
        if self.read_uses_assessed(read, clearance) {
            if let Some(why) = self.read_clearance_gap(read) {
                return Some(DischargeBar::FindingsRead(why));
            }
        }
        if read.author_assumed {
            return Some(DischargeBar::AuthorAssumed);
        }
        self.authorship_match(shipped, production, read.author, models)
            .map(DischargeBar::Authored)
    }
}

/// The author the ledger credits that a read is by, and the observed model
/// that named it where the read's recorded model did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorship {
    pub identity: String,
    pub observed: Option<crate::model::ReaderModel>,
}

/// A recorded verdict or audit, as the discharge rule reads it.
pub(super) struct Read<'a> {
    tiebreak_reviewer: Option<&'a crate::policy::TiebreakReviewer>,
    tiebreak_target: Option<&'a str>,
    session: Option<&'a str>,
    event_id: &'a str,
    origin: &'a str,
    created_at: chrono::DateTime<chrono::Utc>,
    verdict: Verdict,
    author_assumed: bool,
    author: &'a str,
    model: Option<&'a str>,
    observed: Option<&'a str>,
    /// The models independence judges the read under.
    judged: Vec<crate::model::ReaderModel>,
    /// What the read covered. A verdict records no extent.
    extent: Option<&'a crate::extent::Extent>,
    audit: bool,
}

impl<'a> Read<'a> {
    fn audit(audit: &'a AuditVerdictEntry) -> Self {
        Self {
            tiebreak_reviewer: audit.tiebreak_reviewer.as_ref(),
            tiebreak_target: audit.tiebreak_target.as_deref(),
            session: audit.session.as_deref(),
            event_id: &audit.event_id,
            origin: &audit.origin_replica_id,
            created_at: audit.created_at,
            verdict: audit.verdict,
            author_assumed: audit.author_assumed(),
            author: audit.effective_author(),
            model: audit.model.as_deref(),
            observed: audit.observed_model.as_deref(),
            judged: audit.judged_models(),
            extent: audit.extent.as_ref(),
            audit: true,
        }
    }

    fn verdict(verdict: &'a VerdictEntry) -> Self {
        Self {
            tiebreak_reviewer: verdict.tiebreak_reviewer.as_ref(),
            tiebreak_target: verdict.tiebreak_target.as_deref(),
            session: verdict.session.as_deref(),
            event_id: &verdict.event_id,
            origin: &verdict.origin_replica_id,
            created_at: verdict.created_at,
            verdict: verdict.verdict,
            author_assumed: verdict.author_assumed(),
            author: verdict.effective_author(),
            model: verdict.model.as_deref(),
            observed: verdict.observed_model.as_deref(),
            judged: verdict.judged_models(),
            extent: None,
            audit: false,
        }
    }
}

/// Without a target ladder only a person can clear an assessed read.
pub fn clearance_gap(author: &str, model: Option<&str>) -> Option<FindingsReason> {
    if crate::coordinate::is_person(author) {
        return None;
    }
    let Some(model) = model.filter(|model| !model.trim().is_empty()) else {
        return Some(FindingsReason::ModelUnrecorded);
    };
    if crate::model::model_effort(model).is_none() {
        return Some(FindingsReason::EffortUnrecorded);
    }
    Some(FindingsReason::NoLadder)
}

#[derive(Debug, Clone)]
pub struct LadderClearance {
    pub gap: Option<FindingsReason>,
}

/// Why an agent's read records findings without clearing, under
/// `review_clearance = "assessed"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingsReason {
    Ladder {
        code: &'static str,
        message: String,
    },
    /// The read records no model for its agent subject.
    ModelUnrecorded,
    NoLadder,
    EffortUnrecorded,
}

impl FindingsReason {
    pub fn remedy(&self) -> &'static str {
        match self {
            Self::Ladder { .. } => "a clearing read under the target review ladder",
            _ => "a person's review or a clearing read under a target review ladder",
        }
    }

    pub fn qualifiers(&self) -> Vec<ReviewQualifier> {
        match self {
            Self::Ladder {
                code: "same-family",
                ..
            } => vec![ReviewQualifier::SameFamily],
            Self::Ladder {
                code: "below-floor",
                ..
            } => vec![ReviewQualifier::BelowFloor],
            Self::Ladder {
                code: "same-model-lower-effort",
                ..
            } => vec![ReviewQualifier::SameModel],
            _ => Vec::new(),
        }
    }

    /// The stable name a projection lists beside the read.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ladder { code, .. } => code,
            Self::ModelUnrecorded => "model-unrecorded",
            Self::NoLadder => "no-ladder",
            Self::EffortUnrecorded => "effort-unrecorded",
        }
    }

    /// Why the read does not clear, phrased to follow "the read".
    pub fn reason(&self) -> String {
        match self {
            Self::Ladder { message, .. } => {
                format!("has a ladder judgment that does not clear: {message}")
            }
            Self::ModelUnrecorded => "records no model for its agent subject".into(),
            Self::NoLadder => "has no applicable review ladder".into(),
            Self::EffortUnrecorded => {
                "records a model without an effort, so the assessed effort is unestablished".into()
            }
        }
    }
}

/// Why a recorded read leaves review debt owed. A debt is discharged by a
/// read that approves or requests changes, recorded after it was declared, by an identity the ledger
/// does not credit with the work, subject to clearance and coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DischargeBar {
    /// The read came from a replica this ledger grants no review authority.
    NoReviewAuthority,
    /// The read predates the debt it would answer.
    BeforeDeclaration,
    /// The read judged nothing: `comment-only`.
    CommentOnly,
    /// arc assumed the reader's identity; nobody declared it.
    AuthorAssumed,
    /// The reader is this identity the ledger credits with the work.
    Authored(Authorship),
    /// Under `review_clearance = "assessed"`, the read finds but does not
    /// clear.
    FindingsRead(FindingsReason),
    /// The shipped range has no ledger authorship to compare against.
    NoAuthorshipRecord,
    /// The read's extent does not cover the obligation's.
    ExtentUncovered(crate::extent::CoverageGap),
}

impl DischargeBar {
    /// The bar's stable name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoReviewAuthority => "no-review-authority",
            Self::BeforeDeclaration => "before-declaration",
            Self::CommentOnly => "comment-only",
            Self::AuthorAssumed => "author-assumed",
            Self::Authored(_) => "authored",
            Self::FindingsRead(_) => "findings-read",
            Self::NoAuthorshipRecord => "no-authorship-record",
            Self::ExtentUncovered(_) => "extent-uncovered",
        }
    }

    /// Why the read does not discharge, phrased to follow "this read".
    pub fn reason(&self) -> String {
        match self {
            Self::NoReviewAuthority => {
                "comes from a replica this ledger grants no review authority".into()
            }
            Self::BeforeDeclaration => "was recorded before the debt was declared".into(),
            Self::CommentOnly => "is comment-only: a read that neither approves nor requests \
                                  changes discharges no debt"
                .into(),
            Self::AuthorAssumed => "is by an identity arc assumed rather than one declared".into(),
            Self::Authored(Authorship {
                identity,
                observed: None,
            }) => format!("is by {identity}, whom the ledger credits with the work"),
            Self::Authored(Authorship {
                identity,
                observed: Some(reader),
            }) => format!(
                "is by {identity}, whom the ledger credits with the work: the reader's session \
                 store observed model {} where the read records {}",
                reader.model,
                reader.declared.as_deref().unwrap_or_default()
            ),
            Self::NoAuthorshipRecord => {
                "cannot be compared with authorship: the shipped range has no ledger record".into()
            }
            Self::ExtentUncovered(gap) => format!(
                "is partial coverage ({}): it {}",
                gap.as_str(),
                gap.reason()
            ),
            Self::FindingsRead(why) => format!(
                "is a findings read: it {}; obtain {}",
                why.reason(),
                why.remedy()
            ),
        }
    }
}

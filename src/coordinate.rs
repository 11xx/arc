//! What a write may record where a model coordinate or an identity belongs.
//!
//! Readers are lenient: [`crate::trailers::value_is_readable`] accepts any
//! `x:y` and any `name <addr>`, so historical events, imported bundles and
//! old commit messages reduce exactly as they were written. Planner credit
//! requires valid coordinates, including when read from stored metadata. A fresh write is
//! held to more. A placeholder or a session id is not a coordinate, and a
//! value nobody can establish is omitted rather than recorded as one.

use crate::trailers::value_is_readable;

/// Spellings that stand in for a value nobody established. A segment equal to
/// one of these, trimmed and compared without case, names nothing.
const PLACEHOLDERS: [&str; 12] = [
    "unknown",
    "unset",
    "none",
    "null",
    "n/a",
    "na",
    "tbd",
    "undefined",
    "?",
    "-",
    "<synthetic>",
    "synthetic",
];

/// The harness, id and declared model of an `--on-behalf-of` subject shaped
/// `harness:id[:model[#effort]]`, a trailing parenthesized label ignored. It
/// says nothing about whether the id names a session. The declared model
/// is preserved for validation, including an empty model or effort.
pub(crate) fn session_subject(subject: &str) -> Option<(&str, &str, Option<&str>)> {
    let subject = subject.trim();
    let subject = match subject.split_once(" (") {
        Some((head, label)) if label.ends_with(')') => head,
        _ => subject,
    };
    let (harness, rest) = subject.split_once(':')?;
    let (id, model) = match rest.split_once(':') {
        Some((id, model)) => (id, Some(model)),
        None => (rest, None),
    };
    (crate::model::plain_session_id(harness) && crate::model::plain_session_id(id))
        .then_some((harness, id, model))
}

/// A represented session or a sessionless model declaration.
pub(crate) struct ModelSubject<'a> {
    pub harness: &'a str,
    pub session: Option<&'a str>,
    pub model: Option<&'a str>,
}

impl<'a> ModelSubject<'a> {
    pub fn parse(subject: &'a str) -> Option<Self> {
        // Session syntax takes precedence over every ambiguous model slug.
        if let Some((harness, id, model)) = session_subject(subject) {
            return Some(Self {
                harness,
                session: Some(id),
                model,
            });
        }
        let (harness, model) = subject.trim().split_once(':')?;
        if !crate::model::plain_session_id(harness) || model.contains(':') {
            return None;
        }
        // Keep empty segments for the write-time refusal even with --model.
        let empty_segment = model
            .split_once('#')
            .is_some_and(|(name, effort)| name.trim().is_empty() || effort.trim().is_empty());
        (crate::model::portable_coordinate(model) || empty_segment).then_some(Self {
            harness,
            session: None,
            model: Some(model),
        })
    }
}

/// Why a value is not something a write may record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Defect {
    /// Neither `harness:model[#effort]` nor `Name <email>` on one line.
    Unreadable,
    /// A harness, model or effort segment, or the whole value, is a
    /// placeholder.
    Placeholder,
    /// A `harness:session` actor whose session segment is empty.
    EmptyActorSession,
    /// The model segment is a session id.
    SessionId,
    /// A `Name <address>` whose name carries a `:` or whose address carries
    /// no `@`.
    NotAnAddress,
}

impl Defect {
    /// Why the value cannot be recorded, as a clause a refusal or a report
    /// places after the value it describes.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Defect::Unreadable => "expected harness:model[#effort] or Name <email> on one line",
            Defect::Placeholder => "a placeholder is not a coordinate",
            Defect::EmptyActorSession => "a harness:session actor needs a nonempty session",
            Defect::SessionId => "a session id is not a model",
            Defect::NotAnAddress => "Name <email> needs a name without ':' and an address with '@'",
        }
    }
}

/// Whether a value, trimmed and compared without case, is a placeholder.
pub(crate) fn is_placeholder(value: &str) -> bool {
    let value = value.trim();
    PLACEHOLDERS
        .iter()
        .any(|placeholder| placeholder.eq_ignore_ascii_case(value))
}

/// Whether a model segment is a session id: UUID-shaped (8-4-4-4-12 hex), or
/// equal to `session` when the caller knows the acting one.
pub(crate) fn is_session_id(segment: &str, session: Option<&str>) -> bool {
    let segment = segment.trim();
    if session.is_some_and(|session| !session.trim().is_empty() && session.trim() == segment) {
        return true;
    }
    let groups: Vec<&str> = segment.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

/// What is wrong with a declared `model[#effort]`, if anything.
pub(crate) fn model_defect(value: &str, session: Option<&str>) -> Option<Defect> {
    let (model, effort) = match value.split_once('#') {
        Some((model, effort)) => (model, Some(effort)),
        None => (value, None),
    };
    if model.trim().is_empty() || effort.is_some_and(|effort| effort.trim().is_empty()) {
        return Some(Defect::Unreadable);
    }
    if is_placeholder(model) || effort.is_some_and(is_placeholder) {
        return Some(Defect::Placeholder);
    }
    is_session_id(model, session).then_some(Defect::SessionId)
}

/// Whether a recorded model names a coordinate rather than an absent value,
/// placeholder or session id.
pub(crate) fn model_recorded(model: Option<&str>, session: Option<&str>) -> bool {
    model.is_some_and(|model| model_defect(model, session).is_none())
}

/// The spelling of an established model and harness in a text view.
#[derive(Clone, Copy)]
pub(crate) enum ModelStyle {
    Coordinate,
    Annotation,
    Via,
}

/// A recorded producer model, validated before it is presented as a coordinate.
/// Missing and defective models name only the established harness.
pub(crate) fn display_model(
    harness: Option<&str>,
    model: Option<&str>,
    session: Option<&str>,
    style: ModelStyle,
) -> String {
    let harness = harness.filter(|value| !value.trim().is_empty() && !is_placeholder(value));
    if !model_recorded(model, session) {
        return match harness {
            Some(harness) => format!("{harness} (model not recorded)"),
            None => "model not recorded".to_string(),
        };
    }
    let model = model.expect("an established model is present");
    match (harness, style) {
        (Some(harness), ModelStyle::Coordinate) => format!("{harness}:{model}"),
        (Some(harness), ModelStyle::Annotation) => format!("{harness} ({model})"),
        (Some(harness), ModelStyle::Via) => format!("{model} via {harness}"),
        (None, _) => model.to_string(),
    }
}

/// What is wrong with an actor, if anything.
///
/// Actors are free-form: a person's name, an agent label, or the
/// `harness:session` form arc derives, so a session id in the second segment
/// is an actor and not a defect. A value that is itself a placeholder names
/// nobody, and so does a `harness:model` form carrying one. A `harness:session`
/// actor needs a nonempty session.
pub(crate) fn actor_defect(value: &str) -> Option<Defect> {
    if is_placeholder(value) {
        return Some(Defect::Placeholder);
    }
    if is_human(value) {
        return None;
    }
    let (harness, rest) = value.split_once(':')?;
    if rest.trim().is_empty() {
        return Some(Defect::EmptyActorSession);
    }
    let (model, effort) = match rest.split_once('#') {
        Some((model, effort)) => (model, Some(effort)),
        None => (rest, None),
    };
    (is_placeholder(harness) || is_placeholder(model) || effort.is_some_and(is_placeholder))
        .then_some(Defect::Placeholder)
}

/// What keeps a role value from being a fresh coordinate; `None` when it is
/// one.
///
/// A fresh value is a human `Name <address>`, whose name carries no `:` and
/// whose address carries an `@`, or an agent `harness:model[#effort]` whose
/// segments are nonempty, are no placeholder and whose model is no session id.
/// `claude:<synthetic>` reads as a person `claude:` at `synthetic`, which is
/// how the lenient reader accepts it; it is an agent form with a placeholder
/// model.
pub(crate) fn coordinate_defect(value: &str, session: Option<&str>) -> Option<Defect> {
    if !value_is_readable(value) {
        return Some(Defect::Unreadable);
    }
    let value = value.trim();
    if is_human(value) {
        return None;
    }
    let Some((harness, rest)) = value.split_once(':') else {
        return Some(Defect::NotAnAddress);
    };
    if harness.trim().is_empty() {
        return Some(Defect::Unreadable);
    }
    if is_placeholder(harness) {
        return Some(Defect::Placeholder);
    }
    model_defect(rest, session)
}

/// Whether `value` names a person, `Name <address>`, rather than an agent.
pub(crate) fn is_person(value: &str) -> bool {
    is_human(value)
}

/// `Name <address>`: a name with no `:`, and an address with an `@`.
fn is_human(value: &str) -> bool {
    let Some((name, address)) = value.trim().rsplit_once('<') else {
        return false;
    };
    let Some(address) = address.strip_suffix('>') else {
        return false;
    };
    !name.trim().is_empty() && !name.contains(':') && address.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "019f0000-0000-7000-8000-00000000000a";

    #[test]
    fn recorded_model_display_validates_every_style() {
        for style in [
            ModelStyle::Coordinate,
            ModelStyle::Annotation,
            ModelStyle::Via,
        ] {
            for model in [
                Some(UUID),
                Some("recording-key#high"),
                Some(" Unknown "),
                Some("m#none"),
                Some(""),
                None,
            ] {
                assert_eq!(
                    display_model(Some("codex"), model, Some("recording-key"), style),
                    "codex (model not recorded)"
                );
                for harness in [None, Some("unknown"), Some("")] {
                    assert_eq!(
                        display_model(harness, model, Some("recording-key"), style),
                        "model not recorded"
                    );
                }
            }
        }
        assert_eq!(
            display_model(Some("codex"), Some("m#high"), None, ModelStyle::Coordinate),
            "codex:m#high"
        );
        assert_eq!(
            display_model(Some("codex"), Some("m#high"), None, ModelStyle::Annotation),
            "codex (m#high)"
        );
        assert_eq!(
            display_model(Some("codex"), Some("m#high"), None, ModelStyle::Via),
            "m#high via codex"
        );
    }

    #[test]
    fn placeholders_are_matched_trimmed_and_without_case() {
        for value in [
            "unknown",
            " Unknown ",
            "UNSET",
            "none",
            "Null",
            "n/a",
            "N/A",
            "na",
            "TBD",
            "undefined",
            "?",
            "-",
            "<synthetic>",
            "<SYNTHETIC>",
            "synthetic",
        ] {
            assert!(is_placeholder(value), "{value:?}");
        }
        for value in ["unknown-harness", "gpt-6.1-sol", "nan", "--", "", "tester"] {
            assert!(!is_placeholder(value), "{value:?}");
        }
    }

    #[test]
    fn session_ids_are_uuid_shaped_or_the_acting_session() {
        assert!(is_session_id(UUID, None));
        assert!(is_session_id(&UUID.to_uppercase(), None));
        assert!(is_session_id("session-a", Some("session-a")));
        for value in [
            "019f0000-0000-7000-8000-00000000000",
            "019f0000-0000-7000-8000-00000000000g",
            "019f00000000700080000000000000000a",
            "gpt-6.1-sol",
        ] {
            assert!(!is_session_id(value, None), "{value:?}");
        }
        assert!(!is_session_id("gpt-6.1-sol", Some("session-a")));
        assert!(!is_session_id("gpt-6.1-sol", Some(" ")));
    }

    #[test]
    fn declared_models_refuse_placeholders_and_session_ids() {
        assert_eq!(model_defect("unknown", None), Some(Defect::Placeholder));
        assert_eq!(model_defect("None#high", None), Some(Defect::Placeholder));
        assert_eq!(
            model_defect("gpt-6#unknown", None),
            Some(Defect::Placeholder)
        );
        assert_eq!(model_defect(UUID, None), Some(Defect::SessionId));
        assert_eq!(
            model_defect("session-a#low", Some("session-a")),
            Some(Defect::SessionId)
        );
        for value in [
            "gpt-6.1-sol#xhigh",
            "claude-haiku-5-5#high",
            "unknown-harness#low",
        ] {
            assert_eq!(model_defect(value, Some("session-a")), None, "{value:?}");
        }
    }

    #[test]
    fn actors_refuse_placeholders_and_keep_session_forms() {
        for value in [
            "unknown",
            " None ",
            "pi:unknown",
            "unknown:gpt-6",
            "codex:gpt-6#tbd",
            "claude:<synthetic>",
        ] {
            assert_eq!(actor_defect(value), Some(Defect::Placeholder), "{value:?}");
        }
        for value in [
            "tester",
            "opus-implementer",
            &format!("codex:{UUID}"),
            "test:session-a",
            "codex:gpt-6.1-sol#xhigh",
            "Ada Lovelace <ada@example.org>",
        ] {
            assert_eq!(actor_defect(value), None, "{value:?}");
        }
    }

    #[test]
    fn role_values_are_fresh_coordinates_only() {
        let uuid_coordinate = format!("codex:{UUID}");
        let table: [(&str, Option<Defect>); 14] = [
            ("codex:gpt-6.1-sol#xhigh", None),
            ("claude:claude-haiku-5-5#high", None),
            ("Ada Lovelace <ada@example.org>", None),
            ("codex:unknown", Some(Defect::Placeholder)),
            ("codex:gpt-6#none", Some(Defect::Placeholder)),
            ("unknown:gpt-6", Some(Defect::Placeholder)),
            ("pi:N/A#high", Some(Defect::Placeholder)),
            ("claude:<synthetic>", Some(Defect::Placeholder)),
            (&uuid_coordinate, Some(Defect::SessionId)),
            ("Ada <ada>", Some(Defect::NotAnAddress)),
            ("codex:", Some(Defect::Unreadable)),
            ("unknown", Some(Defect::Unreadable)),
            ("codex:gpt\n#high", Some(Defect::Unreadable)),
            ("", Some(Defect::Unreadable)),
        ];
        for (value, defect) in table {
            assert_eq!(coordinate_defect(value, None), defect, "{value:?}");
        }
        assert_eq!(
            coordinate_defect("test:session-a", Some("session-a")),
            Some(Defect::SessionId)
        );
    }

    #[test]
    fn the_lenient_reader_still_accepts_what_freshness_refuses() {
        for value in [
            "codex:unknown",
            &format!("codex:{UUID}"),
            "claude:<synthetic>",
            "Ada <ada>",
        ] {
            assert!(value_is_readable(value), "{value:?}");
            assert!(coordinate_defect(value, None).is_some(), "{value:?}");
        }
    }

    #[test]
    fn mixed_grammar_values_cannot_supply_empty_agent_segments() {
        for value in [
            "codex:#high<fixture>",
            "codex:  #high<fixture>",
            ":model<fixture>",
        ] {
            assert!(value_is_readable(value), "{value:?}");
            assert_eq!(
                coordinate_defect(value, None),
                Some(Defect::Unreadable),
                "{value:?}"
            );
        }
    }

    #[test]
    fn declared_model_segments_must_be_nonempty() {
        for value in ["", "#high", "   #high", "model#", "model#  "] {
            assert_eq!(
                model_defect(value, None),
                Some(Defect::Unreadable),
                "{value:?}"
            );
        }
    }
}

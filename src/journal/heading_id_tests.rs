use super::entry_heading;

#[test]
fn heading_indentation_respects_markdown_columns() {
    for indent in ["", " ", "  ", "   "] {
        assert_eq!(
            position_heading_id(&format!("{indent}### Position pos-example")).as_deref(),
            Some("pos-example")
        );
    }
    for indent in ["    ", "\t", "   \t"] {
        assert_eq!(
            position_heading_id(&format!("{indent}### Position pos-example")),
            None
        );
    }
}

fn position_heading_id(line: &str) -> Option<String> {
    entry_heading(line).and_then(|(kind, id)| (kind == "position").then_some(id).flatten())
}

/// The id is the whole word or nothing. Reading up to the first character
/// that cannot be in an id would turn a malformed heading into a valid one,
/// and a heading that falsely matches a recorded position hides the very
/// disagreement `unplaced` exists to report.
#[test]
fn a_heading_id_is_the_whole_word_or_nothing() {
    assert_eq!(
        position_heading_id("### Position pos-01abc (m via h, t)").as_deref(),
        Some("pos-01abc")
    );
    assert_eq!(
        position_heading_id("### Position pos-manual").as_deref(),
        Some("pos-manual")
    );
    // No suffix is not an id, however much it looks like a prefix.
    assert_eq!(position_heading_id("### Position pos-"), None);
    // Trailing punctuation belongs to the word, so the word is not an id.
    assert_eq!(position_heading_id("### Position pos-punct!"), None);
    assert_eq!(position_heading_id("### Position pos-a.b"), None);
    // A heading with no id at all: the ordinary hand-written case.
    assert_eq!(position_heading_id("### Position (m via h, t)"), None);
    assert_eq!(position_heading_id("## Position pos-01abc"), None);
}

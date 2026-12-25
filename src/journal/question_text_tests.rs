use super::question_text;
use std::io::Write;

fn fixture(body: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(body.as_bytes()).unwrap();
    file
}

/// The id must end at a boundary. Matching a prefix would answer a
/// request for `q-a` with `q-a1`'s prose, and prompt somebody with a
/// question they were not asked.
#[test]
fn a_longer_id_sharing_a_prefix_is_not_matched() {
    let file = fixture(concat!(
        "### Question q-a1 (opening, t) - x | y\n\nLonger.\n\n",
        "### Question q-a (opening, t) - x | y\n\nShorter.\n",
    ));
    assert_eq!(
        question_text(file.path(), "q-a", &[], "").as_deref(),
        Some("Shorter.")
    );
    assert_eq!(
        question_text(file.path(), "q-a1", &[], "").as_deref(),
        Some("Longer.")
    );
}

/// A fenced block quoting the conventions is prose, exactly as it is for
/// position headings.
#[test]
fn a_fenced_example_is_not_read_as_the_question() {
    let file = fixture(concat!(
        "```\n### Question q-a (opening, t) - x | y\n\nAn example.\n```\n\n",
        "### Question q-a (opening, t) - x | y\n\nThe real one.\n",
    ));
    assert_eq!(
        question_text(file.path(), "q-a", &[], "").as_deref(),
        Some("The real one.")
    );
}

#[test]
fn indented_fence_markers_do_not_hide_a_question() {
    for indent in ["    ", "\t", "   \t"] {
        let file = fixture(&format!(
            "{indent}```md\n\n### Question q-a (opening, t) - x | y\n\nThe real one.\n"
        ));
        assert_eq!(
            question_text(file.path(), "q-a", &[], "").as_deref(),
            Some("The real one.")
        );
    }
}

/// A block that was hand-edited away degrades to absent rather than to
/// the next block's prose.
#[test]
fn a_missing_block_yields_nothing() {
    let file = fixture("# Title\n\nNo question blocks here.\n");
    assert_eq!(question_text(file.path(), "q-a", &[], ""), None);
}

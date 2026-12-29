//! Checks the shared XML before accepting it. The semantic model intentionally ignores unknown
//! data; that must not let a live writer store content the editor cannot open or attribute.

mod migrations;

use std::collections::HashMap;

use write_doc::model::names::*;
use write_doc::ydoc;
use yrs::types::text::YChange;
use yrs::{
    Any, BranchID, ID, Map, Out, ReadTxn, Snapshot, StateVector, Text, Transact, Xml, XmlFragment,
    XmlOut,
};

use crate::error::{ApiError, ApiResult};

pub(super) fn validate(doc: &yrs::Doc) -> ApiResult<()> {
    let fragment = ydoc::fragment(doc);
    let txn = doc.transact();
    if txn.root_refs().any(|(name, _)| {
        if name == ydoc::FRAGMENT {
            txn.get_map(name).is_some_and(|map| map.len(&txn) != 0)
        } else {
            !migrations::valid(&txn, name)
        }
    }) || !children(&txn, &fragment, "doc")
    {
        return Err(ApiError::invalid(
            "That change contains content the editor can't read.",
        ));
    }
    Ok(())
}

fn block(tag: &str) -> bool {
    matches!(
        tag,
        PARAGRAPH
            | HEADING
            | BULLET_LIST
            | ORDERED_LIST
            | TASK_LIST
            | BLOCKQUOTE
            | CODE_BLOCK
            | HORIZONTAL_RULE
            | IMAGE
            | TABLE
            | BLOCK_MATH
            | TABLE_OF_CONTENTS
    )
}

fn children<T: ReadTxn, F: XmlFragment>(txn: &T, parent: &F, tag: &str) -> bool {
    parent.children(txn).all(|child| match child {
        XmlOut::Element(el) => {
            let kind = el.tag().to_string();
            let allowed = match tag {
                "doc" | BLOCKQUOTE | LIST_ITEM | TASK_ITEM | TABLE_CELL | TABLE_HEADER => {
                    block(&kind)
                }
                PARAGRAPH | HEADING => matches!(
                    kind.as_str(),
                    HARD_BREAK | INLINE_MATH | FOOTNOTE | DOC_LINK | INLINE_IMAGE
                ),
                BULLET_LIST | ORDERED_LIST => kind == LIST_ITEM,
                TASK_LIST => kind == TASK_ITEM,
                TABLE => kind == TABLE_ROW,
                TABLE_ROW => matches!(kind.as_str(), TABLE_CELL | TABLE_HEADER),
                _ => false,
            };
            allowed
                && el
                    .attributes(txn)
                    .all(|(key, value)| attribute(&kind, key, &value))
                && children(txn, &el, &kind)
        }
        XmlOut::Text(text) if matches!(tag, PARAGRAPH | HEADING | CODE_BLOCK) => {
            text.diff(txn, YChange::identity).iter().all(|run| {
                matches!(run.insert, Out::Any(Any::String(_)))
                    && run.attributes.as_ref().is_none_or(|attrs| {
                        attrs.iter().all(|(name, value)| {
                            let name = name.split("--").next().unwrap_or(name);
                            (tag != CODE_BLOCK
                                || matches!(name, SUGGESTION_INSERT | SUGGESTION_DELETE))
                                && mark(name, value)
                        })
                    })
            })
        }
        _ => false,
    })
}

fn nullable(value: &Any) -> bool {
    matches!(value, Any::Null | Any::Undefined)
}

fn string(value: &Any) -> bool {
    matches!(value, Any::String(_))
}

fn integer(value: &Any, min: i64, max: i64) -> bool {
    matches!(value, Any::Number(number) if number.as_i64().is_some_and(|n| n >= min && n <= max))
}

fn dimension(value: &Any) -> bool {
    nullable(value)
        || integer(value, 1, u32::MAX as i64)
        || matches!(value, Any::String(s) if s.parse::<u32>().is_ok_and(|n| n > 0))
}

fn alignment(value: &Any) -> bool {
    nullable(value)
        || matches!(value, Any::String(s) if matches!(s.as_ref(), "left" | "center" | "right" | "justify"))
}

fn attribute(tag: &str, key: &str, value: &Out) -> bool {
    let Out::Any(value) = value else { return false };
    if key == "suggestion" {
        return nullable(value) || suggestion(value, true);
    }
    match (tag, key) {
        (HEADING, "level") => integer(value, 1, 6),
        (ORDERED_LIST, "start") => integer(value, 0, u32::MAX as i64),
        (ORDERED_LIST, "type") => {
            nullable(value)
                || matches!(value, Any::String(s) if matches!(s.as_ref(), "1" | "a" | "A" | "i" | "I"))
        }
        (TASK_ITEM, "checked") => matches!(value, Any::Bool(_)),
        (CODE_BLOCK, "language") => nullable(value) || string(value),
        (IMAGE | INLINE_IMAGE, "src" | "alt" | "title") => nullable(value) || string(value),
        (IMAGE | INLINE_IMAGE, "width" | "height") => dimension(value),
        (INLINE_IMAGE, "link" | "linkTitle") => nullable(value) || string(value),
        (TABLE_CELL | TABLE_HEADER, "colspan" | "rowspan") => integer(value, 1, u32::MAX as i64),
        (TABLE_CELL | TABLE_HEADER, "colwidth") => {
            nullable(value)
                || matches!(value, Any::Array(widths) if !widths.is_empty() && widths.iter().all(|w| integer(w, 0, u32::MAX as i64)))
        }
        // The shared schema's textAlign is canonical. Tiptap also emits its unused align default.
        (TABLE_CELL | TABLE_HEADER, "textAlign") => alignment(value),
        (TABLE_CELL | TABLE_HEADER, "align") => nullable(value),
        (BLOCK_MATH | INLINE_MATH, "latex") | (FOOTNOTE, "content") | (DOC_LINK, "title") => {
            string(value)
        }
        (DOC_LINK, "alias") => nullable(value) || string(value),
        _ => false,
    }
}

fn suggestion(value: &Any, structural: bool) -> bool {
    let Any::Map(attrs) = value else { return false };
    let text = |key: &str| matches!(attrs.get(key), Some(Any::String(s)) if !s.is_empty());
    attrs
        .keys()
        .all(|key| matches!(key.as_str(), "id" | "author") || structural && key == "kind")
        && text("id")
        && text("author")
        && (!structural
            || matches!(attrs.get("kind"), Some(Any::String(s)) if s.as_ref() == "insert" || s.as_ref() == "delete"))
}

fn mark(name: &str, value: &Any) -> bool {
    let allowed: &[&str] = match name {
        SUGGESTION_INSERT | SUGGESTION_DELETE => {
            return nullable(value) || suggestion(value, false);
        }
        BOLD | ITALIC | UNDERLINE | STRIKE | CODE | SUBSCRIPT | SUPERSCRIPT => &[],
        LINK => &["href", "target", "rel", "class", "title"],
        TEXT_STYLE | HIGHLIGHT => &["color"],
        _ => return false,
    };
    if nullable(value) {
        return true;
    }
    let Any::Map(attrs) = value else { return false };
    attrs
        .iter()
        .all(|(key, value)| allowed.contains(&key.as_str()) && (nullable(value) || string(value)))
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Suggestion {
    id: String,
    author: String,
    kind: String,
}

fn suggested(value: &Any, kind: &str) -> Option<Suggestion> {
    let Any::Map(attrs) = value else { return None };
    let string = |key: &str| match attrs.get(key) {
        Some(Any::String(s)) => Some(s.to_string()),
        _ => None,
    };
    Some(Suggestion {
        id: string("id")?,
        author: string("author")?,
        kind: if kind.is_empty() {
            string("kind")?
        } else {
            kind.into()
        },
    })
}

fn branch_id<B: AsRef<yrs::branch::Branch>>(branch: &B) -> Option<ID> {
    match branch.as_ref().id() {
        BranchID::Nested(id) => Some(id),
        _ => None,
    }
}

/// The runs of text and structural nodes carrying a suggestion, retaining their Yjs identity.
struct Suggested {
    texts: Vec<Vec<(ID, u32, Vec<Suggestion>)>>,
    nodes: HashMap<ID, Suggestion>,
}

fn suggestions(doc: &yrs::Doc) -> Suggested {
    fn walk<F: XmlFragment>(
        txn: &mut yrs::TransactionMut,
        parent: &F,
        shown: &Snapshot,
        empty: &Snapshot,
        out: &mut Suggested,
    ) {
        for child in parent.children(txn).collect::<Vec<_>>() {
            match child {
                XmlOut::Element(el) => {
                    if let Some(Out::Any(value)) = el.get_attribute(txn, "suggestion")
                        && let (Some(id), Some(suggestion)) =
                            (branch_id(&el), suggested(&value, ""))
                    {
                        out.nodes.insert(id, suggestion);
                    }
                    walk(txn, &el, shown, empty, out);
                }
                XmlOut::Text(text) => {
                    let mut runs = vec![];
                    for run in text.diff_range(txn, Some(shown), Some(empty), YChange::identity) {
                        let (Some(change), Out::Any(Any::String(text))) = (run.ychange, run.insert)
                        else {
                            continue;
                        };
                        let len = text.encode_utf16().count() as u32;
                        if len == 0 {
                            continue;
                        }
                        let mut marks = Vec::new();
                        if let Some(attrs) = run.attributes.as_ref() {
                            for (key, value) in attrs.iter() {
                                let mark = match key.split("--").next().unwrap_or(key) {
                                    SUGGESTION_INSERT => suggested(value, "insert"),
                                    SUGGESTION_DELETE => suggested(value, "delete"),
                                    _ => None,
                                };
                                if let Some(mark) = mark {
                                    marks.push(mark);
                                }
                            }
                            if marks.len() > 1 {
                                marks.sort_unstable();
                                marks.dedup();
                            }
                        }
                        runs.push((change.id, len, marks));
                    }
                    out.texts.push(runs);
                }
                _ => {}
            }
        }
    }
    let fragment = ydoc::fragment(doc);
    let mut txn = doc.transact_mut();
    let shown = txn.snapshot();
    let empty = Snapshot::new(StateVector::default(), yrs::IdSet::default());
    let mut out = Suggested {
        texts: vec![],
        nodes: HashMap::new(),
    };
    walk(&mut txn, &fragment, &shown, &empty, &mut out);
    out
}

/// Editors may type into an existing suggestion, inheriting its mark. Reusing that mark in a
/// separate passage, or marking existing unrelated characters with it, is a new false attribution.
pub(super) fn foreign_suggestions(before: &yrs::Doc, after: &yrs::Doc, author: &str) -> bool {
    let after = suggestions(after);
    // Nobody else's suggestion is in the doc now, so nothing can claim to be one.
    if after
        .nodes
        .values()
        .chain(after.texts.iter().flatten().flat_map(|(_, _, marks)| marks.iter()))
        .all(|s| s.author == author)
    {
        return false;
    }
    let old = suggestions(before);
    if after.nodes.iter().any(|(id, suggestion)| {
        suggestion.author != author && old.nodes.get(id) != Some(suggestion)
    }) {
        return true;
    }
    let mut known: HashMap<yrs::ClientID, Vec<(u32, u32, Vec<Suggestion>)>> = HashMap::new();
    for (id, len, marks) in old.texts.into_iter().flatten() {
        known
            .entry(id.client)
            .or_default()
            .push((id.clock, id.clock.saturating_add(len), marks));
    }
    for runs in known.values_mut() {
        runs.sort_unstable_by_key(|run| run.0);
    }
    for runs in after.texts {
        let mut foreign: Vec<&Suggestion> = Vec::new();
        for (_, _, marks) in &runs {
            for s in marks {
                if s.author != author && !foreign.contains(&s) {
                    foreign.push(s);
                }
            }
        }
        for suggestion in foreign {
            let mut at = 0;
            while at < runs.len() {
                if !runs[at].2.contains(suggestion) {
                    at += 1;
                    continue;
                }
                let end = runs[at..]
                    .iter()
                    .position(|run| !run.2.contains(suggestion))
                    .map_or(runs.len(), |n| at + n);
                let mut anchored = false;
                for (id, len, _) in &runs[at..end] {
                    let Some(old) = known.get(&id.client) else {
                        continue;
                    };
                    let run_end = id.clock.saturating_add(*len);
                    let first = old.partition_point(|run| run.1 <= id.clock);
                    for run in old[first..].iter().take_while(|run| run.0 < run_end) {
                        if !run.2.contains(suggestion) {
                            return true;
                        }
                        anchored = true;
                    }
                }
                if !anchored {
                    return true;
                }
                at = end;
            }
        }
    }
    false
}

/// Older interrupted builds stored text proposals inside code blocks. Keep those unchanged,
/// but new code proposals use node attributes because the editor's code blocks have no marks.
pub(super) fn new_code_marks(before: &yrs::Doc, after: &yrs::Doc) -> bool {
    fn collect(doc: &yrs::Doc) -> HashMap<ID, yrs::types::Attrs> {
        fn walk<F: XmlFragment>(
            txn: &mut yrs::TransactionMut,
            parent: &F,
            shown: &Snapshot,
            empty: &Snapshot,
            code: bool,
            out: &mut HashMap<ID, yrs::types::Attrs>,
        ) {
            for child in parent.children(txn).collect::<Vec<_>>() {
                match child {
                    XmlOut::Element(el) => {
                        walk(txn, &el, shown, empty, el.tag().as_ref() == CODE_BLOCK, out)
                    }
                    XmlOut::Text(text) if code => {
                        for run in text.diff_range(txn, Some(shown), Some(empty), YChange::identity)
                        {
                            let (Some(change), Out::Any(Any::String(text)), Some(attrs)) =
                                (run.ychange, run.insert, run.attributes)
                            else {
                                continue;
                            };
                            if attrs.is_empty() {
                                continue;
                            }
                            let mut clock = change.id.clock;
                            for ch in text.chars() {
                                out.insert(ID::new(change.id.client, clock), (*attrs).clone());
                                clock += ch.len_utf16() as u32;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let fragment = ydoc::fragment(doc);
        let mut txn = doc.transact_mut();
        let shown = txn.snapshot();
        let empty = Snapshot::new(StateVector::default(), yrs::IdSet::default());
        let mut out = HashMap::new();
        walk(&mut txn, &fragment, &shown, &empty, false, &mut out);
        out
    }
    let old = collect(before);
    collect(after)
        .iter()
        .any(|(id, attrs)| old.get(id) != Some(attrs))
}

/// Browser formatting not represented in the semantic model must not let a commenter make
/// direct edits. Defaults are equivalent to absent attributes; a proposed insertion can carry
/// its own formatting, since rejecting that proposal removes the whole insertion.
pub(super) fn unmodeled_changes(before: &yrs::Doc, after: &yrs::Doc, author: &str) -> bool {
    fn collect(doc: &yrs::Doc, author: &str) -> HashMap<ID, HashMap<String, Any>> {
        fn walk<F: XmlFragment>(
            txn: &mut yrs::TransactionMut,
            parent: &F,
            shown: &Snapshot,
            empty: &Snapshot,
            author: &str,
            out: &mut HashMap<ID, HashMap<String, Any>>,
        ) {
            for child in parent.children(txn).collect::<Vec<_>>() {
                match child {
                    XmlOut::Element(el) => {
                        if let Some(Out::Any(value)) = el.get_attribute(txn, "suggestion")
                            && suggested(&value, "")
                                .is_some_and(|s| s.kind == "insert" && s.author == author)
                        {
                            continue;
                        }
                        let attrs: HashMap<String, Any> = el
                            .attributes(txn)
                            .filter_map(|(key, value)| {
                                let Out::Any(value) = value else { return None };
                                let ignored = matches!(
                                    (el.tag().as_ref(), key),
                                    (IMAGE | INLINE_IMAGE, "width" | "height")
                                        | (TABLE_CELL | TABLE_HEADER, "colwidth")
                                        | (ORDERED_LIST, "type")
                                );
                                (ignored && !nullable(&value)).then(|| (key.to_string(), value))
                            })
                            .collect();
                        if !attrs.is_empty()
                            && let Some(id) = branch_id(&el)
                        {
                            out.insert(id, attrs);
                        }
                        walk(txn, &el, shown, empty, author, out);
                    }
                    XmlOut::Text(text) => {
                        for run in text.diff_range(txn, Some(shown), Some(empty), YChange::identity)
                        {
                            let (Some(change), Out::Any(Any::String(text)), Some(attrs)) =
                                (run.ychange, run.insert, run.attributes)
                            else {
                                continue;
                            };
                            if attrs.iter().any(|(name, value)| {
                                name.split("--").next() == Some(SUGGESTION_INSERT)
                                    && suggested(value, "insert")
                                        .is_some_and(|s| s.author == author)
                            }) {
                                continue;
                            }
                            let mut ignored = HashMap::new();
                            for (name, value) in attrs.iter() {
                                if name.split("--").next() != Some(LINK) {
                                    continue;
                                }
                                let Any::Map(values) = value else { continue };
                                for key in ["target", "rel", "class"] {
                                    if let Some(value) = values.get(key)
                                        && !nullable(value)
                                    {
                                        let default = matches!((key, value), ("target", Any::String(s)) if s.as_ref() == "_blank")
                                            || matches!((key, value), ("rel", Any::String(s)) if s.as_ref() == "noopener noreferrer nofollow");
                                        if !default {
                                            ignored.insert(key.to_owned(), value.clone());
                                        }
                                    }
                                }
                            }
                            if !ignored.is_empty() {
                                let mut clock = change.id.clock;
                                for ch in text.chars() {
                                    out.insert(ID::new(change.id.client, clock), ignored.clone());
                                    clock += ch.len_utf16() as u32;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let fragment = ydoc::fragment(doc);
        let mut txn = doc.transact_mut();
        let shown = txn.snapshot();
        let empty = Snapshot::new(StateVector::default(), yrs::IdSet::default());
        let mut out = HashMap::new();
        walk(&mut txn, &fragment, &shown, &empty, author, &mut out);
        out
    }
    collect(before, author) != collect(after, author)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::{XmlElementPrelim, XmlTextPrelim};

    #[test]
    fn unknown_content_is_rejected_even_when_the_model_ignores_it() {
        let doc = ydoc::new_ydoc(10);
        ydoc::with_txn(&doc, |txn, frag| {
            ydoc::write_all(txn, frag, &write_doc::from_markdown("Known text.\n"))
        });
        assert!(validate(&doc).is_ok());
        let before = ydoc::read_doc(&doc);
        ydoc::with_txn(&doc, |txn, frag| {
            frag.insert(txn, 1, XmlElementPrelim::empty("unrecognized"));
        });
        assert_eq!(ydoc::read_doc(&doc), before);
        assert!(validate(&doc).is_err());
    }

    #[test]
    fn another_root_or_stray_text_is_rejected() {
        let doc = ydoc::new_ydoc(10);
        ydoc::with_txn(&doc, |txn, frag| {
            frag.insert(txn, 0, XmlTextPrelim::new("stray"));
        });
        assert!(validate(&doc).is_err());
        let doc = ydoc::new_ydoc(20);
        doc.get_or_insert_text("elsewhere")
            .insert(&mut doc.transact_mut(), 0, "hidden");
        assert!(validate(&doc).is_err());
    }

    fn clone_doc(doc: &yrs::Doc, client: u64) -> yrs::Doc {
        use yrs::updates::decoder::Decode;
        let copy = ydoc::new_ydoc(client);
        let bytes = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        copy.transact_mut()
            .apply_update(yrs::Update::decode_v1(&bytes).unwrap())
            .unwrap();
        copy
    }

    fn proposal(author: &str) -> Any {
        Any::Map(std::sync::Arc::new(HashMap::from([
            ("id".into(), Any::String("s_proposal".into())),
            ("author".into(), Any::String(author.into())),
            ("kind".into(), Any::String("insert".into())),
        ])))
    }

    #[test]
    fn browser_defaults_and_structural_proposals_are_valid_but_wrong_values_are_not() {
        let doc = ydoc::new_ydoc(10);
        ydoc::with_txn(&doc, |txn, frag| {
            ydoc::write_all(
                txn,
                frag,
                &write_doc::from_markdown(
                    "# Heading\n\n1. item\n\n![picture](picture.png)\n\n|A|B|\n|-|-|\n|a|b|\n",
                ),
            );
            for child in frag.children(txn).collect::<Vec<_>>() {
                if let XmlOut::Element(el) = child {
                    el.insert_attribute(txn, "suggestion", proposal("author"));
                }
            }
        });
        assert!(validate(&doc).is_ok());
        for (tag, key, value) in [
            (ORDERED_LIST, "type", Any::Null),
            (TABLE_CELL, "align", Any::Null),
            (TABLE_HEADER, "textAlign", Any::String("center".into())),
            (INLINE_IMAGE, "width", Any::Null),
            (IMAGE, "width", Any::String("120".into())),
            (CODE_BLOCK, "language", Any::Null),
        ] {
            assert!(attribute(tag, key, &Out::Any(value)), "{tag}.{key}");
        }
        for (tag, key, value) in [
            (HEADING, "level", Any::from(999)),
            (HEADING, "level", Any::from(1.5)),
            (IMAGE, "src", Any::Map(Default::default())),
            (TABLE_CELL, "colspan", Any::from(0)),
            (TABLE_CELL, "colwidth", Any::String("100,100".into())),
            (TASK_ITEM, "checked", Any::String("true".into())),
            (TABLE_CELL, "textAlign", Any::String("broken".into())),
        ] {
            assert!(!attribute(tag, key, &Out::Any(value)), "{tag}.{key}");
        }
        assert!(!mark("unknown", &Any::Null));
        assert!(!mark(
            BOLD,
            &Any::Map(std::sync::Arc::new(HashMap::from([(
                "script".into(),
                Any::String("hidden".into())
            )])))
        ));
    }

    #[test]
    fn commenter_formatting_cannot_hide_outside_the_semantic_model() {
        let before = ydoc::new_ydoc(10);
        ydoc::with_txn(&before, |txn, frag| {
            ydoc::write_all(
                txn,
                frag,
                &write_doc::from_markdown("![picture](picture.png)\n"),
            )
        });
        let after = clone_doc(&before, 20);
        ydoc::with_txn(&after, |txn, frag| {
            let XmlOut::Element(image) = frag.get(txn, 0).unwrap() else {
                panic!()
            };
            image.insert_attribute(txn, "width", Any::from(120));
        });
        assert!(validate(&after).is_ok());
        assert_eq!(ydoc::read_doc(&before), ydoc::read_doc(&after));
        assert!(unmodeled_changes(&before, &after, "author"));
        let proposed = clone_doc(&before, 30);
        ydoc::with_txn(&proposed, |txn, frag| {
            let image = frag.insert(txn, 1, XmlElementPrelim::empty(IMAGE));
            image.insert_attribute(txn, "src", "proposed.png");
            image.insert_attribute(txn, "width", Any::from(120));
            image.insert_attribute(txn, "suggestion", proposal("author"));
        });
        assert!(validate(&proposed).is_ok());
        assert!(!unmodeled_changes(&before, &proposed, "author"));
    }

    #[test]
    fn structural_proposals_cannot_be_reused_to_forge_a_new_nodes_author() {
        let before = ydoc::new_ydoc(10);
        ydoc::with_txn(&before, |txn, frag| {
            let image = frag.insert(txn, 0, XmlElementPrelim::empty(IMAGE));
            image.insert_attribute(txn, "src", "picture.png");
            image.insert_attribute(txn, "suggestion", proposal("alice"));
        });
        let after = clone_doc(&before, 20);
        assert!(!foreign_suggestions(&before, &after, "bob"));
        ydoc::with_txn(&after, |txn, frag| {
            let image = frag.insert(txn, 1, XmlElementPrelim::empty(IMAGE));
            image.insert_attribute(txn, "src", "forged.png");
            image.insert_attribute(txn, "suggestion", proposal("alice"));
        });
        assert!(foreign_suggestions(&before, &after, "bob"));
    }

    #[test]
    fn legacy_code_suggestions_remain_but_new_code_text_marks_are_refused() {
        let before = ydoc::new_ydoc(10);
        ydoc::with_txn(&before, |txn, frag| {
            let code = frag.insert(txn, 0, XmlElementPrelim::empty(CODE_BLOCK));
            let text = code.insert(txn, 0, XmlTextPrelim::new("legacy"));
            let mut attrs = yrs::types::Attrs::new();
            let Any::Map(proposal) = proposal("author") else {
                panic!()
            };
            let mut proposal = (*proposal).clone();
            proposal.remove("kind");
            attrs.insert(
                SUGGESTION_INSERT.into(),
                Any::Map(std::sync::Arc::new(proposal)),
            );
            text.format(txn, 0, 6, attrs);
        });
        let after = clone_doc(&before, 20);
        assert!(!new_code_marks(&before, &after));
        ydoc::with_txn(&after, |txn, frag| {
            let XmlOut::Element(code) = frag.get(txn, 0).unwrap() else {
                panic!()
            };
            let XmlOut::Text(text) = code.get(txn, 0).unwrap() else {
                panic!()
            };
            text.insert(txn, 3, "new");
        });
        assert!(new_code_marks(&before, &after));
    }

    /// The original character-by-character reference check, kept in tests to verify run comparison.
    fn foreign_suggestions_reference(before: &yrs::Doc, after: &yrs::Doc, author: &str) -> bool {
        struct OldSuggested {
            texts: Vec<Vec<(ID, Option<Suggestion>)>>,
            nodes: HashMap<ID, Suggestion>,
        }
        fn collect(doc: &yrs::Doc) -> OldSuggested {
            fn walk<F: XmlFragment>(
                txn: &mut yrs::TransactionMut,
                parent: &F,
                shown: &Snapshot,
                empty: &Snapshot,
                out: &mut OldSuggested,
            ) {
                for child in parent.children(txn).collect::<Vec<_>>() {
                    match child {
                        XmlOut::Element(el) => {
                            if let Some(Out::Any(value)) = el.get_attribute(txn, "suggestion")
                                && let (Some(id), Some(suggestion)) =
                                    (branch_id(&el), suggested(&value, ""))
                            {
                                out.nodes.insert(id, suggestion);
                            }
                            walk(txn, &el, shown, empty, out);
                        }
                        XmlOut::Text(text) => {
                            let mut characters = vec![];
                            for run in text.diff_range(txn, Some(shown), Some(empty), YChange::identity) {
                                let (Some(change), Out::Any(Any::String(text))) = (run.ychange, run.insert)
                                else {
                                    continue;
                                };
                                let suggestion = run.attributes.as_ref().and_then(|attrs| {
                                    attrs.iter().find_map(|(key, value)| {
                                        match key.split("--").next().unwrap_or(key) {
                                            SUGGESTION_INSERT => suggested(value, "insert"),
                                            SUGGESTION_DELETE => suggested(value, "delete"),
                                            _ => None,
                                        }
                                    })
                                });
                                let mut clock = change.id.clock;
                                for ch in text.chars() {
                                    characters.push((ID::new(change.id.client, clock), suggestion.clone()));
                                    clock += ch.len_utf16() as u32;
                                }
                            }
                            out.texts.push(characters);
                        }
                        _ => {}
                    }
                }
            }
            let fragment = ydoc::fragment(doc);
            let mut txn = doc.transact_mut();
            let shown = txn.snapshot();
            let empty = Snapshot::new(StateVector::default(), yrs::IdSet::default());
            let mut out = OldSuggested { texts: vec![], nodes: HashMap::new() };
            walk(&mut txn, &fragment, &shown, &empty, &mut out);
            out
        }
        let old = collect(before);
        let old_chars: HashMap<ID, Option<Suggestion>> = old.texts.into_iter().flatten().collect();
        let after = collect(after);
        if after.nodes.iter().any(|(id, suggestion)| {
            suggestion.author != author && old.nodes.get(id) != Some(suggestion)
        }) {
            return true;
        }
        for characters in after.texts {
            let mut at = 0;
            while at < characters.len() {
                let suggestion = characters[at].1.as_ref();
                let end = characters[at..]
                    .iter()
                    .position(|(_, s)| s.as_ref() != suggestion)
                    .map(|n| at + n)
                    .unwrap_or(characters.len());
                if let Some(suggestion) = suggestion.filter(|s| s.author != author) {
                    let mut anchored = false;
                    for (id, _) in &characters[at..end] {
                        if let Some(old) = old_chars.get(id) {
                            if old.as_ref() != Some(suggestion) {
                                return true;
                            }
                            anchored = true;
                        }
                    }
                    if !anchored {
                        return true;
                    }
                }
                at = end;
            }
        }
        false
    }

    #[test]
    fn foreign_suggestions_matches_character_reference_on_random_changes() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn upto(&mut self, n: usize) -> usize {
                (self.next() as usize) % n
            }
        }

        const AUTHORS: [&str; 3] = ["alice", "bob", "carol"];
        const IDS: [&str; 3] = ["s_1", "s_2", "s_3"];
        const CHUNKS: [&str; 7] = ["a", "bc", " ", "é", "日", "🎉", "x🎉y"];

        fn text_mark(id: &str, author: &str, delete: bool, replace_other: bool) -> yrs::types::Attrs {
            let mut attrs = yrs::types::Attrs::new();
            let (key, other) = if delete {
                (SUGGESTION_DELETE, SUGGESTION_INSERT)
            } else {
                (SUGGESTION_INSERT, SUGGESTION_DELETE)
            };
            attrs.insert(
                key.into(),
                Any::Map(std::sync::Arc::new(HashMap::from([
                    ("id".into(), Any::String(id.into())),
                    ("author".into(), Any::String(author.into())),
                ]))),
            );
            if replace_other {
                attrs.insert(other.into(), Any::Null);
            }
            attrs
        }

        fn clear_marks() -> yrs::types::Attrs {
            let mut attrs = yrs::types::Attrs::new();
            attrs.insert(SUGGESTION_INSERT.into(), Any::Null);
            attrs.insert(SUGGESTION_DELETE.into(), Any::Null);
            attrs
        }

        fn node_mark(id: &str, author: &str, delete: bool) -> Any {
            Any::Map(std::sync::Arc::new(HashMap::from([
                ("id".into(), Any::String(id.into())),
                ("author".into(), Any::String(author.into())),
                ("kind".into(), Any::String(if delete { "delete" } else { "insert" }.into())),
            ])))
        }

        fn collect_texts(doc: &yrs::Doc) -> Vec<yrs::XmlTextRef> {
            fn walk<T: ReadTxn, F: XmlFragment>(txn: &T, parent: &F, out: &mut Vec<yrs::XmlTextRef>) {
                for child in parent.children(txn) {
                    match child {
                        XmlOut::Element(el) => walk(txn, &el, out),
                        XmlOut::Text(text) => out.push(text),
                        _ => {}
                    }
                }
            }
            let fragment = ydoc::fragment(doc);
            let txn = doc.transact();
            let mut out = vec![];
            walk(&txn, &fragment, &mut out);
            out
        }

        fn collect_elements(doc: &yrs::Doc) -> Vec<yrs::XmlElementRef> {
            fn walk<T: ReadTxn, F: XmlFragment>(txn: &T, parent: &F, out: &mut Vec<yrs::XmlElementRef>) {
                for child in parent.children(txn) {
                    if let XmlOut::Element(el) = child {
                        walk(txn, &el, out);
                        out.push(el);
                    }
                }
            }
            let fragment = ydoc::fragment(doc);
            let txn = doc.transact();
            let mut out = vec![];
            walk(&txn, &fragment, &mut out);
            out
        }

        fn utf16_boundaries(t: &yrs::XmlTextRef, doc: &yrs::Doc) -> Vec<u32> {
            let txn = doc.transact();
            let mut offsets = vec![0u32];
            let mut pos = 0u32;
            for run in t.diff(&txn, YChange::identity) {
                if let Out::Any(Any::String(s)) = run.insert {
                    for ch in s.chars() {
                        pos += ch.len_utf16() as u32;
                        offsets.push(pos);
                    }
                }
            }
            offsets
        }

        fn apply_op(doc: &yrs::Doc, rng: &mut Rng, allow_overlap: bool) {
            let replace_other = !allow_overlap;
            let op = rng.upto(11);
            let texts = collect_texts(doc);
            match op {
                // Plain insert into a text node
                0 if !texts.is_empty() => {
                    let t = &texts[rng.upto(texts.len())];
                    let bounds = utf16_boundaries(t, doc);
                    let at = bounds[rng.upto(bounds.len())];
                    let chunk = CHUNKS[rng.upto(CHUNKS.len())];
                    t.insert(&mut doc.transact_mut(), at, chunk);
                }
                // Insert with a suggestion mark (own or forged foreign)
                1 | 2 if !texts.is_empty() => {
                    let t = &texts[rng.upto(texts.len())];
                    let bounds = utf16_boundaries(t, doc);
                    let at = bounds[rng.upto(bounds.len())];
                    let chunk = CHUNKS[rng.upto(CHUNKS.len())];
                    let attrs = text_mark(IDS[rng.upto(IDS.len())], AUTHORS[rng.upto(AUTHORS.len())], rng.upto(2) == 1, replace_other);
                    t.insert_with_attributes(&mut doc.transact_mut(), at, chunk, attrs);
                }
                // Delete a slice of text (may remove anchor chars or split runs)
                3 if !texts.is_empty() => {
                    let t = &texts[rng.upto(texts.len())];
                    let bounds = utf16_boundaries(t, doc);
                    if bounds.len() > 1 {
                        let a = rng.upto(bounds.len() - 1);
                        let b = a + 1 + rng.upto(bounds.len() - 1 - a);
                        t.remove_range(&mut doc.transact_mut(), bounds[a], bounds[b] - bounds[a]);
                    }
                }
                // Format existing range with a suggestion mark (re-attributing existing text)
                4 | 5 if !texts.is_empty() => {
                    let t = &texts[rng.upto(texts.len())];
                    let bounds = utf16_boundaries(t, doc);
                    if bounds.len() > 1 {
                        let a = rng.upto(bounds.len() - 1);
                        let b = a + 1 + rng.upto(bounds.len() - 1 - a);
                        let attrs = text_mark(IDS[rng.upto(IDS.len())], AUTHORS[rng.upto(AUTHORS.len())], rng.upto(2) == 1, replace_other);
                        t.format(&mut doc.transact_mut(), bounds[a], bounds[b] - bounds[a], attrs);
                    }
                }
                // Clear suggestion marks on a range (splitting or accepting/rejecting)
                6 if !texts.is_empty() => {
                    let t = &texts[rng.upto(texts.len())];
                    let bounds = utf16_boundaries(t, doc);
                    if bounds.len() > 1 {
                        let a = rng.upto(bounds.len() - 1);
                        let b = a + 1 + rng.upto(bounds.len() - 1 - a);
                        t.format(&mut doc.transact_mut(), bounds[a], bounds[b] - bounds[a], clear_marks());
                    }
                }
                // Insert a new paragraph (optionally inside a blockquote) with optional marked text
                7 => {
                    let chunk = CHUNKS[rng.upto(CHUNKS.len())];
                    let mark_it = rng.upto(2) == 1;
                    let attrs = text_mark(IDS[rng.upto(IDS.len())], AUTHORS[rng.upto(AUTHORS.len())], rng.upto(2) == 1, replace_other);
                    let nested = rng.upto(3) == 0;
                    ydoc::with_txn(doc, |txn, frag| {
                        let idx = if frag.len(txn) == 0 { 0 } else { rng.upto(frag.len(txn) as usize + 1) as u32 };
                        let p = if nested {
                            let bq = frag.insert(txn, idx, XmlElementPrelim::empty(BLOCKQUOTE));
                            bq.insert(txn, 0, XmlElementPrelim::empty(PARAGRAPH))
                        } else {
                            frag.insert(txn, idx, XmlElementPrelim::empty(PARAGRAPH))
                        };
                        let t = p.insert(txn, 0, XmlTextPrelim::new(""));
                        if mark_it {
                            t.insert_with_attributes(txn, 0, chunk, attrs);
                        } else {
                            t.insert(txn, 0, chunk);
                        }
                    });
                }
                // Insert a structural node (image) with optional suggestion attribute
                8 => {
                    let has_mark = rng.upto(2) == 1;
                    let mark = node_mark(IDS[rng.upto(IDS.len())], AUTHORS[rng.upto(AUTHORS.len())], rng.upto(2) == 1);
                    ydoc::with_txn(doc, |txn, frag| {
                        let idx = if frag.len(txn) == 0 { 0 } else { rng.upto(frag.len(txn) as usize + 1) as u32 };
                        let img = frag.insert(txn, idx, XmlElementPrelim::empty(IMAGE));
                        img.insert_attribute(txn, "src", "pic.png");
                        if has_mark {
                            img.insert_attribute(txn, "suggestion", mark);
                        }
                    });
                }
                // Mutate or remove suggestion attribute on an existing element
                9 => {
                    let els = collect_elements(doc);
                    if !els.is_empty() {
                        let el = &els[rng.upto(els.len())];
                        let mut txn = doc.transact_mut();
                        if rng.upto(3) == 0 {
                            el.remove_attribute(&mut txn, &"suggestion");
                        } else {
                            let mark = node_mark(IDS[rng.upto(IDS.len())], AUTHORS[rng.upto(AUTHORS.len())], rng.upto(2) == 1);
                            el.insert_attribute(&mut txn, "suggestion", mark);
                        }
                    }
                }
                // Delete a top-level block
                _ => {
                    ydoc::with_txn(doc, |txn, frag| {
                        let len = frag.len(txn);
                        if len > 1 {
                            frag.remove_range(txn, rng.upto(len as usize) as u32, 1);
                        }
                    });
                }
            }
        }

        /// Character-by-character reference supporting multiple overlapping suggestion marks per character.
        fn foreign_suggestions_multimark_reference(before: &yrs::Doc, after: &yrs::Doc, author: &str) -> bool {
            let expand = |doc: &yrs::Doc| {
                let s = suggestions(doc);
                let texts: Vec<Vec<(ID, Vec<Suggestion>)>> = s
                    .texts
                    .into_iter()
                    .map(|runs| {
                        let mut chars = vec![];
                        for (id, len, marks) in runs {
                            for off in 0..len {
                                chars.push((ID::new(id.client, id.clock + off), marks.clone()));
                            }
                        }
                        chars
                    })
                    .collect();
                (texts, s.nodes)
            };
            let (old_texts, old_nodes) = expand(before);
            let old_chars: HashMap<ID, Vec<Suggestion>> = old_texts.into_iter().flatten().collect();
            let (after_texts, after_nodes) = expand(after);
            if after_nodes.iter().any(|(id, suggestion)| {
                suggestion.author != author && old_nodes.get(id) != Some(suggestion)
            }) {
                return true;
            }
            for characters in after_texts {
                let mut foreign: Vec<&Suggestion> = vec![];
                for (_, marks) in &characters {
                    for s in marks {
                        if s.author != author && !foreign.contains(&s) {
                            foreign.push(s);
                        }
                    }
                }
                for suggestion in foreign {
                    let mut at = 0;
                    while at < characters.len() {
                        if !characters[at].1.contains(suggestion) {
                            at += 1;
                            continue;
                        }
                        let end = characters[at..]
                            .iter()
                            .position(|(_, m)| !m.contains(suggestion))
                            .map_or(characters.len(), |n| at + n);
                        let mut anchored = false;
                        for (id, _) in &characters[at..end] {
                            if let Some(old_marks) = old_chars.get(id) {
                                if !old_marks.contains(suggestion) {
                                    return true;
                                }
                                anchored = true;
                            }
                        }
                        if !anchored {
                            return true;
                        }
                        at = end;
                    }
                }
            }
            false
        }

        let mut rng = Rng(0x5EED_CAFE_BABE_1234);
        let mut refused = 0usize;
        let mut allowed = 0usize;
        let mut client_id = 100u64;

        // 1. 400 random starting documents x 30 random changes each = 12,000 random single-mark changes,
        // compared against the exact original character-by-character implementation.
        for doc_idx in 0..400 {
            client_id += 1;
            let mut base = ydoc::new_ydoc(client_id);
            ydoc::with_txn(&base, |txn, frag| {
                let p = frag.insert(txn, 0, XmlElementPrelim::empty(PARAGRAPH));
                p.insert(txn, 0, XmlTextPrelim::new("hello 🎉 world"));
            });
            let seed_ops = 1 + rng.upto(6);
            for _ in 0..seed_ops {
                client_id += 1;
                base = clone_doc(&base, client_id);
                apply_op(&base, &mut rng, false);
            }

            for step in 0..30 {
                let next_client = if rng.upto(4) == 0 {
                    client_id
                } else {
                    client_id += 1;
                    client_id
                };
                let after = clone_doc(&base, next_client);
                let ops = 1 + rng.upto(3);
                for _ in 0..ops {
                    apply_op(&after, &mut rng, false);
                }
                let actor = AUTHORS[rng.upto(AUTHORS.len())];
                let expected = foreign_suggestions_reference(&base, &after, actor);
                let actual = foreign_suggestions(&base, &after, actor);
                assert_eq!(
                    actual, expected,
                    "single-mark mismatch on doc {doc_idx} step {step} actor {actor}: expected {expected}, got {actual}"
                );
                if actual {
                    refused += 1;
                } else {
                    allowed += 1;
                    if rng.upto(4) == 0 {
                        base = after;
                    }
                }
            }
        }
        assert_eq!(refused + allowed, 12_000);
        assert!(refused > 2_000, "too few forged/refused cases: {refused}");
        assert!(allowed > 2_000, "too few valid/allowed cases: {allowed}");

        // 2. 100 random documents x 30 random changes = 3,000 additional changes with overlapping
        // insert+delete suggestion marks on the same characters, checking deterministic agreement.
        let mut multi_refused = 0usize;
        let mut multi_allowed = 0usize;
        for doc_idx in 0..100 {
            client_id += 1;
            let mut base = ydoc::new_ydoc(client_id);
            ydoc::with_txn(&base, |txn, frag| {
                let p = frag.insert(txn, 0, XmlElementPrelim::empty(PARAGRAPH));
                p.insert(txn, 0, XmlTextPrelim::new("overlap 🎉 test"));
            });
            for _ in 0..(1 + rng.upto(6)) {
                client_id += 1;
                base = clone_doc(&base, client_id);
                apply_op(&base, &mut rng, true);
            }
            for step in 0..30 {
                client_id += 1;
                let after = clone_doc(&base, client_id);
                for _ in 0..(1 + rng.upto(3)) {
                    apply_op(&after, &mut rng, true);
                }
                let actor = AUTHORS[rng.upto(AUTHORS.len())];
                let expected = foreign_suggestions_multimark_reference(&base, &after, actor);
                let actual = foreign_suggestions(&base, &after, actor);
                assert_eq!(
                    actual, expected,
                    "multi-mark mismatch on doc {doc_idx} step {step} actor {actor}: expected {expected}, got {actual}"
                );
                if actual { multi_refused += 1; } else { multi_allowed += 1; }
            }
        }
        assert_eq!(multi_refused + multi_allowed, 3_000);
        assert!(multi_refused > 500 && multi_allowed > 500);
    }
}

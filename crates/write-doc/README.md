# write-doc: the document engine

Last updated: 2026-12-26

## What this is

A Rust library that knows what a Write doc is. It reads and writes Markdown and other formats, stores a doc in its live
form, and works out versions, comparisons and merges. It has no network, database or files of its own. The backend
(`write-api`) is its only user.

## How it works

Every format goes through one model of a doc:

```
Markdown ──────── markdown.rs ─┐
Word, web, … ──── pandoc.rs ───┼── model.rs (Doc) ── ydoc.rs ── the live Yjs doc
the web editor ── prosemirror.rs (out only) ─┘
```

| File | What it does |
| --- | --- |
| `src/model.rs` | The doc model. It has the same nodes and marks as the web editor. `Doc::normalize` repairs shapes the editor would refuse. |
| `src/markdown.rs` | Markdown in and out. Reading a doc's own Markdown back gives the same doc. |
| `src/pandoc.rs` | Every other format, through Pandoc's document tree (JSON). It only converts the tree; `write-api` starts Pandoc. |
| `src/ydoc.rs`, `src/ydoc/` | The live form, laid out exactly as the editor's Yjs binding stores it, and the smallest set of edits that turns one version into another. |
| `src/merge.rs` | Joins a whole new version with what others changed since it was read. What can't be joined is returned as a conflict. |
| `src/history.rs`, `src/history/` | Who changed what, comparing two versions, bringing parts back, and undoing one account's changes. |
| `src/prosemirror.rs` | The doc as the editor's JSON, for read-only pages. |

## Run the tests

```sh
cargo test -p write-doc
```

`tests/formats.rs` and `tests/pandoc.rs` start `pandoc`, so it must be installed. The other tests need nothing.

## Settings, addresses and data

None. It reads no settings, calls no address and stores nothing.

## Things that surprise people

- The model must match the web editor's schema node for node (`web/components/editor/schema.ts`). Change both together,
  or the editor can't open what the backend writes.
- Formatting that Markdown has no sign for (underline, colour, highlight) is written as a few HTML tags and read back.
- A block keeps its Yjs element for as long as it lives. Comments and "who wrote this" depend on that, so an edit
  changes as little as possible instead of rewriting the doc.

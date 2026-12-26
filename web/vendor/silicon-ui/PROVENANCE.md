# Where the Silicon UI parts come from

Last updated: 2026-12-26

Silicon UI is the npm package `@teamofsilicons/silicon-ui`, at the exact version in `package.json`. Its components and
its `styles.css` are used as they are.

Three components in `components/adapted/` are Write's own. They started as copies of Silicon UI's source files (from
`https://ui.teamofsilicons.com/r/<name>.json`, first committed here on 2026-10-17) and were changed since, so they don't
follow the package's updates:

| Component | What Write changed |
| --- | --- |
| `avatar-group` | names show in the shared tooltip, so the top bar cannot cover them |
| `comment-thread` | drafts, voice comments, the look in the margin, sending that can fail |
| `mention-input` | finds people by id and puts trusted contacts first |

`components/site/code-block.module.css` also repeats a few rules of Silicon UI's copy button.

`LICENSE` in this folder is Silicon UI's MIT licence. It covers those copies.

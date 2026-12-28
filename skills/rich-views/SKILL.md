---
name: rich-views
description: Load this before you answer whenever the answer compares numbers or explains how parts connect or how something flows, even if nobody asked for a picture. It tells you to draw it with render_view. Skip it for short factual answers.
---

# Rich Views

With this skill, do not wait to be asked: call `render_view` when a picture explains more than text.
Use text instead for short answers, a single fact or a simple explanation.
Good cases: structure or flow (`graph`), key numbers (`metric`), comparisons (`chart` or `table`), side-by-side details (`tabs`), a short note (`callout`), or a file to open (`file_link`).
Use only widgets that fit the content. Prefer one focused view over a long pile of widgets.

## Shape

```json
{"version":1,"title":"Test time by crate","widgets":[
  {"type":"chart","unit":"s","bars":[{"label":"config","value":12},{"label":"daemon","value":48}]}
]}
```

`version` must be `1`. All strings are 1–256 visible characters.
Use `state` only on `metric` and `callout`: `success`, `warning` or `danger`. There are no colour fields.

## Widgets

- `graph`: `nodes` (`id`, `title`, optional `detail` and `path`) 1–100; `edges` (`from`, `to` referencing node ids) 0–400. Node ids are unique.
- `metric`: `label`, `value`, optional `state`.
- `callout`: `text`, optional `state`.
- `file_link`: `path` to a file, no spaces; optional `:line` suffix.
- `table`: `columns` 1–16 headings; `rows` 0–256, each with one cell per column.
- `chart`: `bars` 1–32 with `label` and numeric `value`; optional `unit`. Negative values show magnitude.
- `tabs`: `tabs` 1–8 with `label` and `widgets`; tabs nest at most 3 levels deep.

## Limits

At most 64 widgets in total, including widgets inside tabs. The JSON is at most 256 KiB.
A view in a message is capped at 480 px high; the rest fades out and shows under "Open in tab".
Put the most important widget first. A view never sends a prompt or runs a command.

# gpui-component (Aurora's copy)

Aurora Launcher's own copy of [gpui-component](https://github.com/longbridge/gpui-component),
taken from revision `ff3eb1128ac1058f1bb88e777744ce1237aa3b79` as vendored by Pandora Launcher.
Aurora maintains it so the library's controls can carry Aurora's square, bevelled design
(`docs/aurora/UI_DESIGN.md`).

| Folder | Crate |
| --- | --- |
| `ui` | `gpui-component` |
| `base` | `gpui-base` |
| `macros` | `gpui-component-macros` |
| `assets` | `gpui-component-assets` |

The folder names match the original repository layout, because the crates refer to each
other by relative path. The workspace `Cargo.toml` points at these copies and excludes this
directory from workspace membership.

Licensed under the Apache License 2.0; see each crate's `LICENSE-APACHE`. Aurora changes are
recorded in Git history.

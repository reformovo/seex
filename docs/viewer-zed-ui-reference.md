# Viewer Zed UI Reference

## Reference

Zed informed the Seex Viewer's application chrome, tabs, project tree, controls,
and interaction states. These sources were recorded on 2026-07-23. [Zed commit
40dc154a7cc28270d2319873b0881ef053dc22b9](https://github.com/zed-industries/zed/commit/40dc154a7cc28270d2319873b0881ef053dc22b9).

## Upstream Sources

| Concern | Zed source at the reference commit | Seex use |
| --- | --- | --- |
| Theme roles | `crates/theme/src/styles.rs`, `crates/theme/src/styles/` | Semantic color roles and appearance hierarchy |
| UI density | `crates/theme/src/ui_density.rs` | Compact/default/comfortable spacing model |
| Spacing and type | `crates/ui/src/styles/spacing.rs`, `typography.rs`, `units.rs` | Token names, sizing rhythm, and text hierarchy |
| Tabs | `crates/ui/src/components/tab.rs`, `tab_bar.rs` | Analysis View tab geometry and selected/inactive treatment |
| Tree rows | `crates/ui/src/components/tree_view_item.rs` | Project/Run disclosure, indentation, selection, and focus |
| Buttons | `crates/ui/src/components/button/` | Toolbar and icon-button states |
| Overlays | `crates/ui/src/components/popover.rs`, `tooltip.rs`, `context_menu.rs` | Metric picker, commands, help, and contextual actions |
| Window chrome | `crates/title_bar/src/title_bar.rs` | Title bar composition and window-level actions |
| Project panel | `crates/project_panel/src/project_panel.rs` | Searchable hierarchical sidebar behavior |
| Workspace | `crates/workspace/src/pane.rs`, `toolbar.rs`, `workspace.rs` | Tab/toolbar/content composition and focus routing |

## Local Adoption

The Viewer owns its adaptations and uses GPUI 0.2.2.
[Viewer manifest](../crates/seex-app/Cargo.toml).

- Semantic appearance roles supply light and dark UI colors, including chart,
  brush, and series colors. [Viewer theme](../crates/seex-app/src/desktop/theme.rs).
- Shared controls include popovers, text inputs, and resize handles.
  [Viewer components](../crates/seex-app/src/desktop/components/).
- The Viewer embeds Zed SVG paths for icons including refresh, plus, close,
  chevron, and ellipsis. [Viewer assets](../crates/seex-app/src/desktop/assets.rs).

## Design Details

- Zed's compact spacing informed the initial geometry of approximately 32
  logical pixels for tabs and 28 for tree rows, with one-pixel separators and
  selected-tab edges. Semantic surfaces, subtle selection fills, and borders
  distinguish panels.
- Hover, press, selection, and visible keyboard focus distinguish interaction
  states. Disabled, pending, and error treatments give feedback where applicable.
- Mouse and keyboard paths invoke the same actions. Tooltips describe icon-only
  controls, and menus and popovers restore focus when dismissed. Tree rows
  distinguish disclosure from selection and use indentation to show hierarchy.

# Viewer setup and workbenches

The Viewer opens existing local stores. A **source** tells it where a store
lives and which Projects to list. A **workbench** remembers what you were
comparing. It does not contain training data.

## Add a source

After the [quickstart](../README.md#quickstart), run `seex app runs` from the
same directory. The argument selects the scope for configuration and autosave;
it does not import the folder. Choose **File → Sources… → Add Sources…**, select
`runs/`, check the `training` Project and click **Save**. Select `baseline` and
`train/loss` in the Viewer. Use **File → Refresh** (⌘R) to read new observations.

Alternatively, in a new setup, create `runs/.seex/config.toml` with:

```toml
schema_version = 1

[sources.local]
path = "."
projects = ["training"]
```

Here `local` is a stable alias. The path is relative to `runs/`, not `.seex/`.
When editing an existing file, keep its [storage settings](native-storage-boundary.md)
and add only the source table. Use **File → Reload Sources** after external edits.
Each alias needs a local path and a nonempty list of Project IDs.

## Return to a comparison

- `seex app runs` loads both `~/.seex/config.toml` and `runs/.seex/config.toml`.
  Different definitions of the same alias conflict. If two aliases point to the
  same directory, the project definition takes precedence.
- The Viewer autosaves Views, Run selections, baseline, pins, metric panels,
  viewport and layout to `runs/.seex/workbench.toml`. Open the same scope again
  to restore it. Cursors, scroll positions and query results are transient.
- `seex app` without a path uses the files under `~/.seex/` instead. Workbenches
  do not merge. Selecting a different Project in the sidebar does not change scope.

## Move a layout to another machine

**File → Export Workbench…** writes a TOML document with source aliases, Project
IDs and Run IDs. It omits paths, credentials and data. Make the actual stores
available separately. **File → Import Workbench…** lets you map aliases to
local sources before replacing the current workbench. References to temporarily
unavailable data are retained. Removing a source from the Viewer does not delete
its catalog or observations.

See [chart semantics](comparison-semantics.md), the [workbench format](../crates/seex-app/src/workbench/toml_document.rs)
and the [original design](https://github.com/reformovo/seex/blob/v0.1.0-beta.7/docs/drafts/viewer-configuration-and-workbench-state.md).

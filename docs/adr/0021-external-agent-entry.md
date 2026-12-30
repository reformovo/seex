# ADR 0021: Use the user's existing Agent to create and revise tools

## Status

Accepted for the conversation entry point. The workflow in
[Spec 0001](../specs/0001-agent-workspace.md) is still a draft.

## Context

A researcher may ask Codex to build a tool today, use it without a model
tomorrow and ask Claude Code or Pi to change its rule later. The second
Agent should not need the first conversation. [ADR 0020](0020-agent-workspace-boundary.md)
places the tool in the local workspace but leaves open where users ask.

## Decision

Users ask in an Agent client they already use. Seex will not build a chat
client, manage model credentials or require a particular Agent for this
workflow. The Agent proposes a tool for the workspace the user selects.
The workspace is where users review, save, reopen and run tools.

To request a revision, the user selects a saved tool in a specific workspace.
A new Agent needs its definition, source references and saved settings, not
the original conversation. Its proposal is relative to that saved version.
A display name or the focused terminal alone cannot identify the target.
Sharing a result for verification is a different action from requesting an edit.

## Alternatives and consequences

An embedded chat could pick up the current selection automatically, but would
make Seex responsible for model access and conversation history. Reusing an
Agent avoids that work at the cost of making the handoff explicit. The user
must be able to see what leaves the workspace. An external client still has
its own permissions and data handling policies. Asking for an edit does not
authorize Seex to send observations, run a proposal or replace the saved tool.

Try Herdr first to put an Agent terminal, the workspace and a training
terminal side by side. This does not select a runtime, an integration protocol
or a tool format. Review and execution permissions still require the separate
decision described in ADR 0020.

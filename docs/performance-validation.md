# Investigating a slow operation

Start with the action a user can reproduce. For example, “zooming into the last
100 Steps of these two Runs stalls” is more useful than a throughput goal.
Note the build, machine, number of Runs, data shape and whether the store was
already open. Use release builds for native tests.

- **Logging:** separate time spent inside `run.log` from queue saturation,
  background writes and the final drain and flush. Check Run diagnostics.
- **Queries:** use the same store, metric, Step range and point limit. Verify
  returned observations and source counts before comparing elapsed times.
- **Viewer:** distinguish reading data from drawing it. A resize should not
  require another read. Test with the interaction that exposed the problem.

If a comparison would change the decision, repeat the same operation before
and after the change under similar conditions. Report the spread as well as a
representative time. Avoid inferring a general speedup from one machine or
adding a permanent benchmark for a one-off investigation.

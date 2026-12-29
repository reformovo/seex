---
status: accepted
---

# Lock a Run's terminal intent on the first finalization request

The Rust Run facade fixes either finished or failed as soon as its first
terminal operation begins, closes metric admission, and lets matching
operations retry incomplete drain, lifecycle, or flush work. A conflicting
outcome fails explicitly instead of changing the Run's meaning across cloned
handles. The Python Run API uses the same Rust facade.

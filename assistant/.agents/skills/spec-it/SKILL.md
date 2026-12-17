---
name: spec-it
description: Turn requirements into an actionable implementation specification and ordered task plan without modifying project source files.
---

# Spec It

Follow this procedure when designing and planning an implementation:

1. **Inspect the codebase and constraints**: Locate relevant modules, existing patterns, dependencies, and repository rules before proposing changes.
2. **Analyze architecture and risks**: Identify key design decisions, integration boundaries, edge cases, and potential regressions.
3. **Decompose into ordered tasks**: Break the work into clear sequential or parallelizable tasks. For each task, specify:
   - Dependencies and target files
   - Existing helpers or patterns to reuse
   - Step-by-step specification and acceptance criteria
   - Concrete validation commands
4. **Stay read-only**: Never modify project source files while planning.

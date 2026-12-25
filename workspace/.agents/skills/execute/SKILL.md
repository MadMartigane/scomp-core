---
name: execute
description: Execute an implementation specification or task plan step-by-step, verify changes against project checks, and report concrete outcomes.
---

# Execute

Follow this procedure when implementing a specification or task plan:

1. **Read the specification**: Review the full plan, acceptance criteria, and any target file constraints before editing.
2. **Verify prerequisites and targets**: Inspect the relevant files and surrounding code to confirm assumptions, types, and existing helpers.
3. **Implement cleanly**: Make focused changes that respect repository conventions, error-handling rules, and scope boundaries. Do not duplicate existing logic.
4. **Verify**: Run the repository's formatting, lint, build, and test commands relevant to the change and confirm they pass without warnings or skipped assertions.
5. **Report**: Summarize the exact files modified, the implemented behavior, and the observed verification command results.

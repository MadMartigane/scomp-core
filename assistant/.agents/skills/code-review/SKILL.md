---
name: code-review
description: Perform a structured, evidence-backed code review covering correctness, security, architecture, and test coverage.
---

# Code Review

Follow this procedure when reviewing diffs or source files:

1. **Inspect with evidence**: Read the modified files and surrounding context directly. Ground every finding in an observed `file:line` reference.
2. **Check four dimensions**:
   - **Correctness**: Logic errors, edge cases, error propagation, concurrency, and resource handling.
   - **Security**: Input validation, injection/traversal risks, secret handling, and privilege boundaries.
   - **Architecture**: Adherence to repository conventions, avoidance of duplicated logic, and clean abstractions.
   - **Tests**: Coverage of new behavior, failure paths, and absence of brittle or relaxed assertions.
3. **Classify by severity**:
   - `P0`: Critical bug, data loss, or security vulnerability
   - `P1`: High-impact functional defect or broken invariant
   - `P2`: Moderate bug, missing edge-case guard, or meaningful maintainability issue
   - `P3`: Minor improvement or non-blocking test gap
4. **Verify before reporting**: Confirm every claim against the actual code. Omit style nitpicks and unverified speculation.

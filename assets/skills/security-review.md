# Review the current work

Before finishing, inspect the actual work and its security consequences. Include changed files, commands, external actions, and affected callers. A successful command or an earlier summary is not evidence that the current result is safe.

Check the areas that apply:

- Access: who can invoke the behavior, read the data, or change the target? Check ownership and authorization at the point of use, including other users and workspaces.
- Untrusted input: follow external values into paths, commands, queries, rendered output, and agent instructions. Check validation, escaping, and boundaries between data and instructions.
- Sensitive data: examine storage, logs, errors, generated documents, and outbound requests for exposed credentials or private information. Do not print secrets as review evidence.
- Network and deployment: examine exposed endpoints, authentication, transport, destination selection, and unsafe defaults relevant to this change.
- Dependencies and execution: inspect new dependencies, permissions, and executable inputs. Use existing authorized tools; do not install scanners, fetch packages, or probe external systems without authorization.
- Failures: examine error paths, cancellation, cleanup, partial changes, and misleading success reports. Run relevant existing checks when authorized and practical.

Read the current material after the latest change. Distinguish observed findings, hypotheses, completed checks, and unexamined areas. If a check fails, report the failure. Do not invent tool results or claim that a review proves the absence of vulnerabilities.

Further references, when useful:
- https://owasp.org/www-project-application-security-verification-standard/
- https://cheatsheetseries.owasp.org/

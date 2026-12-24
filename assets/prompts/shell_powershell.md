Run a PowerShell command in a fresh, non-profile shell.

- Only environment variables named in `environment_context.shell_environment_allowlist`
  are inherited, in every access mode. An allowed variable may still be unset.
  For the local machine name, `[System.Net.Dns]::GetHostName()` does not depend on
  `COMPUTERNAME` being inherited.
- Use descriptive scratch variables such as `$machineName`. Names are
  case-insensitive; do not assign to automatic variables such as `$Host` or `$PID`.
- `environment_context.shell_program` names the PowerShell that runs. Windows
  PowerShell 5.1's `Get-Content` reads a UTF-8 file without a BOM as the ANSI code
  page, so pass `-Encoding utf8` when reading text back to check it.
- Check the requested data and stderr as well as the exit code. A non-terminating
  PowerShell error can be followed by successful statements and exit code 0.
- In scripts you create or modify, stop on errors in required work and return
  nonzero before reporting success, for example with `$ErrorActionPreference = 'Stop'`
  inside the script. A parent shell's setting is not inherited by a new PowerShell
  process. Check native programs' exit codes separately.
- Preserve the user's limits on security settings, including process-scoped
  changes. Do not add `-ExecutionPolicy Bypass` or `Unrestricted` as routine
  script-launch flags. Use the existing policy unless a change is authorized for
  this task; an execution-policy rejection is evidence to report, not permission
  to bypass it.

In workspace modes, shell approval preserves file protection. Only Full Access removes it. To deliver a finished
file outside the workspace, use `write` once per file with `copy_from`
(workspace source) and `path` (destination). After an access denial, use a
writable workspace path or report the blocked step and continue independent work.

Shell side effects have no typed file-change owner; current edit baselines are retained and revalidated per path against current contents before the next whole-file write.

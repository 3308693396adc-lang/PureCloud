<#
.SYNOPSIS
  Report admission availability for the WP-00A experiment.
.DESCRIPTION
  V1.2 has no independently provisioned OS-A authority. A .wsb file specifies
  desired configuration. The running guest needs an independently authenticated
  statement about the configuration the host actually enforced for this launch.
  A digest supplied by the launching process cannot provide that statement.
  This command cannot produce an admission receipt. It performs no file reads,
  network probes, app launches, or privilege changes.
#>
[CmdletBinding()]
param(
    [ValidateSet('OS-A', 'OS-B')]
    [string] $Mode = 'OS-A'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

[ordered] @{
    schema = 'wp00a-admission-unavailable-v12'
    requested_mode = $Mode
    launch_authorized = $false
    trusted_authority_provisioned = $false
    admission = 'blocked'
    missing_independent_evidence = @(
        'Actual isolated guest and launch identity'
        'Effective mapped folders and host access boundary'
        'Effective network-disabled state'
        'Fresh challenge and single-use authorization from a trusted host issuer'
    )
} | ConvertTo-Json -Depth 4

exit 2

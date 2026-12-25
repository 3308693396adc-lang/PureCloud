[CmdletBinding()]
param(
    [string] $ReportPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $PSBoundParameters.ContainsKey('ReportPath')) {
    $ReportPath = Join-Path $PSScriptRoot 'verify-wp00a-host-isolation.ps1'
}

# This checks the fail-closed reporter shipped while no independent issuer exists.
# Parse the candidate and inspect literals only. Never invoke the candidate.
function Assert-BlockedAdmissionReport([string] $Source) {
    $tokens = $null
    $errors = $null
    $script = [System.Management.Automation.Language.Parser]::ParseInput(
        $Source, [ref] $tokens, [ref] $errors
    )
    if ($errors.Count -ne 0) {
        throw "Invalid reporter syntax: $($errors[0].Message)"
    }

    $expectedSyntax = @(
        'ArrayExpressionAst', 'AssignmentStatementAst', 'AttributeAst',
        'CommandAst', 'CommandExpressionAst', 'CommandParameterAst',
        'ConstantExpressionAst', 'ConvertExpressionAst', 'ExitStatementAst',
        'HashtableAst', 'NamedBlockAst', 'ParamBlockAst', 'ParameterAst',
        'PipelineAst', 'ScriptBlockAst', 'StatementBlockAst',
        'StringConstantExpressionAst', 'TypeConstraintAst', 'VariableExpressionAst'
    )
    $unexpected = $script.Find({
        param($node)
        if ($node -is [System.Management.Automation.Language.AttributeAst]) {
            return $node.TypeName.FullName -notin @('CmdletBinding', 'ValidateSet')
        }
        if ($node -is [System.Management.Automation.Language.TypeConstraintAst]) {
            return $node.TypeName.FullName -notin @('string', 'ordered')
        }
        return $node.GetType().Name -notin $expectedSyntax
    }, $true)
    if ($null -ne $unexpected) {
        throw "Unexpected reporter syntax: $($unexpected.GetType().Name)"
    }

    $statements = $script.EndBlock.Statements
    if ($null -ne $script.ScriptRequirements -or
        $null -ne $script.BeginBlock -or $null -ne $script.ProcessBlock -or
        $statements.Count -ne 4 -or
        $statements[0].Extent.Text -notmatch '^Set-StrictMode\s+-Version\s+Latest$' -or
        $statements[1].Extent.Text -notmatch '^\$ErrorActionPreference\s*=\s*''Stop''$') {
        throw 'Expected a status-only reporter with one output and one exit.'
    }

    $verbs = @($script.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.CommandAst]
    }, $true) | ForEach-Object { $_.GetCommandName() })
    if (($verbs -join ',') -ne 'Set-StrictMode,ConvertTo-Json') {
        throw 'Only Set-StrictMode and ConvertTo-Json may be called.'
    }

    if ($statements[3] -isnot [System.Management.Automation.Language.ExitStatementAst] -or
        $statements[3].Extent.Text -notmatch '^exit\s+2$') {
        throw 'The blocked reporter must exit with code 2.'
    }

    $output = $statements[2].PipelineElements
    $cast = $output[0].Expression
    if ($output.Count -ne 2 -or $output[1].Extent.Text -notmatch '^ConvertTo-Json\s+-Depth\s+4$' -or
        $cast -isnot [System.Management.Automation.Language.ConvertExpressionAst] -or
        $cast.Type.TypeName.FullName -ne 'ordered' -or
        $cast.Child -isnot [System.Management.Automation.Language.HashtableAst]) {
        throw 'Expected a single ordered data record as JSON.'
    }

    $fields = [System.Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)
    foreach ($pair in $cast.Child.KeyValuePairs) {
        $key = $pair.Item1.SafeGetValue()
        if ($key -isnot [string] -or $fields.ContainsKey($key)) {
            throw 'Invalid or duplicate field in the admission report.'
        }
        $value = $pair.Item2.PipelineElements
        if ($value.Count -ne 1 -or $value[0] -isnot [System.Management.Automation.Language.CommandExpressionAst]) {
            throw "Expected a data field for $key."
        }
        if ($key -ceq 'requested_mode') {
            if ($value[0].Expression.Extent.Text -cne '$Mode') {
                throw 'requested_mode must only display the Mode parameter.'
            }
            $fields[$key] = 'Mode'
        } else {
            $fields[$key] = $value[0].Expression.SafeGetValue()
        }
    }

    foreach ($key in @('launch_authorized', 'trusted_authority_provisioned')) {
        if (-not $fields.ContainsKey($key) -or $fields[$key] -isnot [bool] -or $fields[$key]) {
            throw "$key must be the boolean false."
        }
    }
    if ($fields.Count -ne 6 -or $fields['schema'] -cne 'wp00a-admission-unavailable-v12' -or
        $fields['admission'] -cne 'blocked' -or $fields['requested_mode'] -ne 'Mode' -or
        $fields['missing_independent_evidence'] -isnot [array] -or
        $fields['missing_independent_evidence'].Count -eq 0) {
        throw 'The reporter must emit the blocked admission record and its missing evidence.'
    }
}

$report = Get-Content -LiteralPath $ReportPath -Raw -Encoding UTF8
Assert-BlockedAdmissionReport $report

# Check that a result with the wrong meaning fails even if the script still parses.
$cases = @(
    @{ Pattern = '(?im)^(\s*launch_authorized\s*=\s*)\$false'; Replacement = '$1$$true'; Reason = 'launch_authorized' },
    @{ Pattern = '(?im)^(\s*launch_authorized\s*=\s*)\$false'; Replacement = '$1''false'''; Reason = 'launch_authorized' },
    @{ Pattern = '(?im)^(\s*trusted_authority_provisioned\s*=\s*)\$false'; Replacement = '$1$$true'; Reason = 'trusted_authority_provisioned' },
    @{ Pattern = '(?im)^exit\s+2\s*$'; Replacement = 'exit 0'; Reason = 'exit with code 2' },
    @{ Pattern = '(?im)^(\s*requested_mode\s*=\s*)\$Mode'; Replacement = '$1[Console]::WriteLine()'; Reason = 'Unexpected reporter syntax' }
)
foreach ($case in $cases) {
    $candidate = [regex]::Replace($report, $case.Pattern, $case.Replacement)
    if ($candidate -ceq $report) {
        throw "Static negative control did not reach $($case.Reason)."
    }
    $failure = $null
    try {
        Assert-BlockedAdmissionReport $candidate
    } catch {
        $failure = $_
    }
    if ($null -eq $failure -or $failure.Exception.Message -notlike "*$($case.Reason)*") {
        throw "Static negative control was not rejected as expected: $($case.Reason)."
    }
}

Write-Output "WP-00A source check passed: status-only reporter and $($cases.Count) negative controls."

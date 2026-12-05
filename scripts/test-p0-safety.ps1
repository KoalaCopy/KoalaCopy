param([string]$Executable = (Join-Path $PSScriptRoot '..\target\debug\koalacopy.exe'))
# Uses only newly-created temporary media and its own isolated task database.
# It does not format volumes, detach disks, or modify existing user media.
$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('koalacopy-p0-safety-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $testRoot | Out-Null
$testPrefix = [IO.Path]::GetFullPath($testRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
$priorState = [Environment]::GetEnvironmentVariable('KOALACOPY_STATE_DB', 'Process')
$env:KOALACOPY_STATE_DB = Join-Path $testRoot 'isolated-state.db'
Write-Host ('Evidence directory: ' + $testRoot)

function Assert-Smoke([bool]$condition, [string]$message) {
    if (!$condition) { throw $message }
}
function Assert-OwnedPath([string]$candidate) {
    $absolute = [IO.Path]::GetFullPath($candidate)
    Assert-Smoke ($absolute.StartsWith($testPrefix, [StringComparison]::OrdinalIgnoreCase)) ('Test mutation escaped isolated directory: ' + $absolute)
    return $absolute
}
function Invoke-SmokeCli([string]$name, [string[]]$arguments) {
    $stdout = Join-Path $testRoot ($name + '.json')
    $stderr = Join-Path $testRoot ($name + '.stderr.txt')
    & $Executable @arguments 2> $stderr | Set-Content -LiteralPath $stdout -Encoding utf8
    $exitCode = $LASTEXITCODE
    $raw = if (Test-Path -LiteralPath $stdout) { Get-Content -LiteralPath $stdout -Raw } else { '' }
    $payload = if ($raw -and $raw.Trim()) { $raw | ConvertFrom-Json } else { $null }
    [pscustomobject]@{ name=$name; exit_code=$exitCode; arguments=$arguments } | ConvertTo-Json -Depth 5 |
        Set-Content -LiteralPath (Join-Path $testRoot ($name + '.invocation.json')) -Encoding utf8
    return [pscustomobject]@{ ExitCode=$exitCode; Payload=$payload; Stdout=$stdout; Stderr=$stderr }
}
function Assert-StrictPass($result, [string]$description) {
    Assert-Smoke ($result.ExitCode -eq 0 -and $result.Payload.strict_validation_passed -eq $true -and
        $result.Payload.validation_policy_version -eq 1 -and $result.Payload.checked_files -gt 0 -and
        @($result.Payload.mismatches).Count -eq 0) ($description + ' did not pass strict verification')
}
function Assert-StrictFailure($result, [string]$description) {
    Assert-Smoke ($result.ExitCode -ne 0 -and $result.Payload -and $result.Payload.strict_validation_passed -eq $false) ($description + ' was not rejected with explicit strict=false')
}

try {
    $source = Join-Path $testRoot 'source'
    $targetA = Join-Path $testRoot 'target-a'
    $targetB = Join-Path $testRoot 'target-b'
    New-Item -ItemType Directory -Path (Join-Path $source 'media'), $targetA, $targetB | Out-Null
    $random = [Random]::new(311)
    $clip = [byte[]]::new(1048593); $random.NextBytes($clip)
    $sound = [byte[]]::new(524321); $random.NextBytes($sound)
    [IO.File]::WriteAllBytes((Assert-OwnedPath (Join-Path $source 'media\clip_01.bin')), $clip)
    [IO.File]::WriteAllBytes((Assert-OwnedPath (Join-Path $source 'audio & note.wav')), $sound)
    [IO.File]::WriteAllText((Assert-OwnedPath (Join-Path $source 'sidecar.xml')), '<metadata>isolated integration fixture</metadata>')

    $inspection = Invoke-SmokeCli '01-inspect-directory' @('inspect', $source, '--json')
    Assert-Smoke ($inspection.ExitCode -eq 0) 'Fresh source inspection failed'
    Assert-Smoke ($inspection.Payload.source_scope_evidence.kind -eq 'directory') 'A subdirectory was incorrectly classified as an entire volume'
    Assert-Smoke ($inspection.Payload.safe_to_format -eq $false) 'Inspection granted format eligibility'
    Assert-Smoke ($inspection.Payload.source_scope_evidence.final_source_rechecked -eq $false) 'Inspection claimed a completed transfer source recheck'
    Assert-Smoke ($inspection.Payload.mhl_inspection.status -eq 'absent') 'Fresh source unexpectedly contains MHL'

    $arguments = @('offload', '--src', $source, '--dst', $targetA, '--dst', $targetB, '--template', 'SafetyFixture', '--hash', 'xxh3,sha256', '--json')
    $first = Invoke-SmokeCli '02-offload-two-directories' $arguments
    Assert-Smoke ($first.ExitCode -eq 0 -and $first.Payload.outcome -eq 'completed') 'The two-destination transfer did not complete'
    Assert-Smoke ($first.Payload.safe_to_format -eq $false -and $first.Payload.safety_decision.eligible -eq $false) 'Directories on one test volume incorrectly granted format eligibility'
    Assert-Smoke ($first.Payload.source_scope_evidence.kind -eq 'directory') 'Transfer changed directory coverage to whole-volume coverage'
    Assert-Smoke ($first.Payload.safety_decision.independent_verified_copies -lt 2) 'Same-volume destinations were counted as two independent copies'
    Assert-Smoke (@($first.Payload.safe_format_reasons).Count -gt 0) 'Ineligible result did not explain its unmet conditions'
    $resolvedA = $first.Payload.destinations[0].resolved_path
    $resolvedB = $first.Payload.destinations[1].resolved_path
    Assert-OwnedPath $resolvedA | Out-Null; Assert-OwnedPath $resolvedB | Out-Null
    Assert-Smoke ([IO.Path]::GetPathRoot($resolvedA) -eq [IO.Path]::GetPathRoot($resolvedB)) 'This fixture is not on the same volume'
    $reports = @(Get-ChildItem -LiteralPath (Join-Path $resolvedA '_koalacopy_reports') -File)
    Assert-Smoke ($reports.Count -gt 0) 'Expected generated delivery reports before strict verification'
    $verifyFirst = Invoke-SmokeCli '03-verify-generated-with-reports' @('verify', $resolvedA, '--json')
    Assert-StrictPass $verifyFirst 'Generated MHL with delivery metadata present'
    Assert-Smoke ($verifyFirst.Payload.checked_files -eq 3) 'Generated metadata was incorrectly included in the media payload'
    $verifyB = Invoke-SmokeCli '04-verify-second-destination' @('verify', $resolvedB, '--json')
    Assert-StrictPass $verifyB 'Second target MHL'

    # A second explicit offload appends a generation after rereading existing media.
    $second = Invoke-SmokeCli '05-offload-second-generation' $arguments
    Assert-Smoke ($second.ExitCode -eq 0 -and $second.Payload.outcome -eq 'completed') 'Second transfer failed to append a compatible MHL generation'
    $verifySecond = Invoke-SmokeCli '06-verify-multi-generation' @('verify', $resolvedA, '--json')
    Assert-StrictPass $verifySecond 'Two-generation history'
    Assert-Smoke ($verifySecond.Payload.chain_generations -ge 2) 'Did not create a historical generation for the tamper check'
    $chainPath = Assert-OwnedPath (Join-Path $resolvedA 'ascmhl\ascmhl_chain.xml')
    $chainBytes = [IO.File]::ReadAllBytes($chainPath)
    $chainText = [Text.Encoding]::UTF8.GetString($chainBytes)
    [xml]$chainDocument = $chainText
    $generationNodes = $chainDocument.SelectNodes("/*[local-name()='ascmhldirectory']/*[local-name()='hashlist']/*[local-name()='path']")
    Assert-Smoke ($generationNodes.Count -ge 2) 'Chain did not contain two committed generations'
    $oldGenerationPath = Assert-OwnedPath (Join-Path (Join-Path $resolvedA 'ascmhl') $generationNodes[0].InnerText)
    $oldGenerationBytes = [IO.File]::ReadAllBytes($oldGenerationPath)
    [IO.File]::AppendAllText($oldGenerationPath, "`n<!-- isolated historical generation tamper -->`n")
    $oldTamper = Invoke-SmokeCli '07-tampered-old-generation' @('verify', $resolvedA, '--json')
    Assert-StrictFailure $oldTamper 'Changed historical generation bytes'
    [IO.File]::WriteAllBytes($oldGenerationPath, $oldGenerationBytes)

    $digestMatch = [regex]::Match($chainText, '<c4>([^<]+)</c4>')
    Assert-Smoke $digestMatch.Success 'Generated chain lacks a C4 digest'
    $digest = $digestMatch.Groups[1].Value
    $replacement = $digest.Substring(0, $digest.Length - 1) + $(if ($digest.EndsWith('1')) { '2' } else { '1' })
    $changedChain = $chainText.Substring(0, $digestMatch.Groups[1].Index) + $replacement + $chainText.Substring($digestMatch.Groups[1].Index + $digest.Length)
    [IO.File]::WriteAllText($chainPath, $changedChain, [Text.UTF8Encoding]::new($false))
    $digestTamper = Invoke-SmokeCli '08-tampered-chain-digest' @('verify', $resolvedA, '--json')
    Assert-StrictFailure $digestTamper 'Changed chain digest'
    [IO.File]::WriteAllBytes($chainPath, $chainBytes)
    $restored = Invoke-SmokeCli '09-restored-history' @('verify', $resolvedA, '--json')
    Assert-StrictPass $restored 'Restored original history'

    $missingFile = Assert-OwnedPath (Join-Path $resolvedA 'media\clip_01.bin')
    $missingBytes = [IO.File]::ReadAllBytes($missingFile)
    Remove-Item -LiteralPath $missingFile
    $missing = Invoke-SmokeCli '10-missing-tracked-media' @('verify', $resolvedA, '--json')
    Assert-StrictFailure $missing 'Missing tracked media'
    Assert-Smoke (@($missing.Payload.mismatches).Count -gt 0) 'Missing media lacked a file-specific mismatch'
    [IO.File]::WriteAllBytes($missingFile, $missingBytes)

    $brokenSource = Join-Path $testRoot 'broken-source'
    $brokenTarget = Join-Path $testRoot 'broken-target'
    New-Item -ItemType Directory -Path $brokenSource, $brokenTarget | Out-Null
    foreach ($entry in Get-ChildItem -LiteralPath $resolvedA -Force) {
        Copy-Item -LiteralPath $entry.FullName -Destination $brokenSource -Recurse
    }
    $brokenChain = Assert-OwnedPath (Join-Path $brokenSource 'ascmhl\ascmhl_chain.xml')
    [IO.File]::WriteAllText($brokenChain, '<ascmhldirectory><broken>', [Text.UTF8Encoding]::new($false))
    $brokenInspection = Invoke-SmokeCli '11-inspect-broken-source-mhl' @('inspect', $brokenSource, '--json')
    Assert-Smoke ($brokenInspection.ExitCode -ne 0 -and $brokenInspection.Payload.mhl_error -and
        $brokenInspection.Payload.mhl_inspection.status -in @('invalid', 'unsupported')) 'Broken source MHL was treated as absent'
    $broken = Invoke-SmokeCli '12-offload-broken-source-mhl' @('offload', '--src', $brokenSource, '--dst', $brokenTarget, '--template', 'MustNotCopy', '--hash', 'xxh3', '--json')
    Assert-Smoke ($broken.ExitCode -ne 0 -and $broken.Payload.outcome -eq 'failed') 'Broken source MHL did not produce a failed task'
    Assert-Smoke ($broken.Payload.safe_to_format -eq $false) 'Broken source MHL granted format eligibility'
    $brokenOutput = Join-Path $brokenTarget 'MustNotCopy'
    foreach ($relative in @('media\clip_01.bin', 'audio & note.wav', 'sidecar.xml')) {
        Assert-Smoke (!(Test-Path -LiteralPath (Join-Path $brokenOutput $relative))) ('Broken source MHL wrote media: ' + $relative)
    }
    $unexpectedTemporaryMedia = @(Get-ChildItem -LiteralPath $brokenTarget -Recurse -Force -File | Where-Object Name -Like '.koalacopy.*.part')
    Assert-Smoke ($unexpectedTemporaryMedia.Count -eq 0) 'Broken source MHL left a media-write temporary file'
    $jobs = Invoke-SmokeCli '13-saved-failed-task' @('jobs', '--json')
    Assert-Smoke (($jobs.Payload | Where-Object id -eq $broken.Payload.queue_entry_id).state -eq 'failed') 'Broken-source failure was not durably saved'

    $historical = Invoke-SmokeCli '14-historical-result' @('result', $first.Payload.job_id, '--json')
    Assert-Smoke ($historical.ExitCode -eq 0 -and $historical.Payload.outcome -eq 'completed') 'Local historical result could not be loaded'
    Assert-Smoke ($historical.Payload.safe_to_format -eq $false -and $historical.Payload.safety_decision.historical -eq $true -and
        $historical.Payload.safety_decision.eligible -eq $false) 'Historical result retained a current safety decision'

    $summary = [pscustomobject]@{
        testRoot=$testRoot; checkedAtChina=[DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM-dd HH:mm:ss zzz')
        executable=$Executable; executableSha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
        inspectedScope=$inspection.Payload.source_scope_evidence.kind; inspectionSafeToFormat=$inspection.Payload.safe_to_format
        twoDestinationOutcome=$first.Payload.outcome; sameVolumeIndependentCopies=$first.Payload.safety_decision.independent_verified_copies
        sameVolumeSafeToFormat=$first.Payload.safe_to_format; safetyReasons=$first.Payload.safe_format_reasons
        generatedMhlStrict=$verifyFirst.Payload.strict_validation_passed; reportsPresentBeforeVerify=$reports.Count
        checkedMediaFiles=$verifyFirst.Payload.checked_files; multiGenerationCount=$verifySecond.Payload.chain_generations
        oldGenerationTamperExit=$oldTamper.ExitCode; chainDigestTamperExit=$digestTamper.ExitCode
        missingTrackedFileExit=$missing.ExitCode; brokenSourceOutcome=$broken.Payload.outcome; brokenSourceNoMediaWritten=$true
        historicalSafeToFormat=$historical.Payload.safe_to_format; historicalDecision=$historical.Payload.safety_decision.historical
    }
    $summary | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $testRoot 'summary.json') -Encoding utf8
    $summary | ConvertTo-Json -Depth 8
} catch {
    [pscustomobject]@{ testRoot=$testRoot; error=$_.Exception.Message; checkedAt=[DateTimeOffset]::Now.ToString('o') } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $testRoot 'failure.json') -Encoding utf8
    throw
} finally {
    [Environment]::SetEnvironmentVariable('KOALACOPY_STATE_DB', $priorState, 'Process')
}

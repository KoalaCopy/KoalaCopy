param([string]$Executable = (Join-Path $PSScriptRoot '..\target\debug\koalacopy.exe'))
$ErrorActionPreference = 'Stop'
$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('koalacopy-p0b-smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $testRoot | Out-Null
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$priorState = [Environment]::GetEnvironmentVariable('KOALACOPY_STATE_DB', 'Process')
$env:KOALACOPY_STATE_DB = Join-Path $testRoot 'isolated-state.db'
$script:ownedProcess = $null
function Invoke-SmokeCli([string]$name, [string[]]$arguments) {
    $stdout = Join-Path $testRoot ($name + '.json')
    $stderr = Join-Path $testRoot ($name + '.stderr.txt')
    & $Executable @arguments 2> $stderr | Set-Content -LiteralPath $stdout -Encoding utf8
    $exitCode = $LASTEXITCODE
    $raw = if (Test-Path -LiteralPath $stdout) { Get-Content -LiteralPath $stdout -Raw } else { '' }
    $payload = if ($raw.Trim()) { $raw | ConvertFrom-Json } else { $null }
    return [pscustomobject]@{ ExitCode=$exitCode; Payload=$payload; Stdout=$stdout; Stderr=$stderr }
}
function Assert-Smoke([bool]$condition, [string]$message) { if (!$condition) { throw $message } }
function File-Evidence([string]$path) {
    $file = Get-Item -LiteralPath $path
    $identityOutput = & fsutil file queryfileid $path
    Assert-Smoke ($LASTEXITCODE -eq 0) ('Cannot query file identity: ' + $path)
    return [pscustomobject]@{ Path=$path; FileId=([regex]::Match(($identityOutput -join ' '), '0x[0-9a-fA-F]+').Value); Length=$file.Length; MtimeUtc=$file.LastWriteTimeUtc.ToString('o'); Sha256=(Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }
}
try {
    $source = Join-Path $testRoot 'partial-source'
    $targetA = Join-Path $testRoot 'partial-a'
    $targetB = Join-Path $testRoot 'partial-b'
    New-Item -ItemType Directory -Path $source, $targetA, (Join-Path $targetB 'FrozenRun') -Force | Out-Null
    $data = [byte[]]::new(1048593)
    [Random]::new(73).NextBytes($data)
    [IO.File]::WriteAllBytes((Join-Path $source '00_conflict.bin'), $data)
    $later = [byte[]]::new(2097161)
    [Random]::new(91).NextBytes($later)
    [IO.File]::WriteAllBytes((Join-Path $source '10_after_conflict.bin'), $later)
    [IO.File]::WriteAllText((Join-Path $source '20_sidecar.xml'), '<clip>metadata after the conflict</clip>')
    $conflictPath = Join-Path $targetB 'FrozenRun\00_conflict.bin'
    $conflicting = [byte[]]$data.Clone()
    $conflicting[0] = $conflicting[0] -bxor 255
    [IO.File]::WriteAllBytes($conflictPath, $conflicting)
    $conflictBefore = File-Evidence $conflictPath
    $partial = Invoke-SmokeCli '01-partial' @('offload','--src',$source,'--dst',$targetA,'--dst',$targetB,'--template','FrozenRun','--hash','xxh3,sha256','--json')
    Assert-Smoke ($partial.ExitCode -ne 0) 'Partial outcome must not return success exit status'
    Assert-Smoke ($partial.Payload.outcome -eq 'partial_success') 'Expected partial_success'
    Assert-Smoke ($partial.Payload.safe_to_format -eq $false) 'Unexpected format permission'
    Assert-Smoke ($partial.Payload.destinations[0].outcome -eq 'completed') 'Healthy A did not complete'
    Assert-Smoke ($partial.Payload.destinations[1].outcome -eq 'partial_success' -and $partial.Payload.destinations[1].verification_status -eq 'failed' -and $partial.Payload.destinations[1].error) 'Conflicting B did not retain its partial outcome and conflict reason'
    Assert-Smoke ((File-Evidence $conflictPath).Sha256 -eq $conflictBefore.Sha256) 'B conflict was overwritten'
    $goodBefore = @('00_conflict.bin','10_after_conflict.bin','20_sidecar.xml') | ForEach-Object { File-Evidence (Join-Path $targetA ('FrozenRun\' + $_)) }
    $goodBefore | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $testRoot '02-good-before.json') -Encoding utf8
    $queueId = $partial.Payload.queue_entry_id
    Assert-Smoke (![string]::IsNullOrEmpty($queueId)) 'Missing persistent queue ID'
    $saved = Invoke-SmokeCli '03-saved-partial' @('jobs','--json')
    Assert-Smoke (($saved.Payload | Where-Object id -eq $queueId).state -eq 'partial_success') 'Partial state did not persist'
    $resolvedConflict = [IO.Path]::GetFullPath($conflictPath)
    Assert-Smoke ($resolvedConflict.StartsWith([IO.Path]::GetFullPath($testRoot) + '\', [StringComparison]::OrdinalIgnoreCase)) 'Conflict cleanup escaped this test directory'
    Remove-Item -LiteralPath $resolvedConflict
    $repair = Invoke-SmokeCli '04-repair-target-2' @('resume',$queueId,'--target','2','--json')
    Assert-Smoke ($repair.ExitCode -eq 0 -and $repair.Payload.outcome -eq 'completed') 'Targeted repair did not complete'
    Assert-Smoke ($repair.Payload.job_id -ne $partial.Payload.job_id) 'Repair did not create a new attempt ID'
    Assert-Smoke ($repair.Payload.queue_entry_id -eq $queueId) 'Repair changed the stable queue ID'
    Assert-Smoke ($repair.Payload.safe_to_format -eq $false) 'Repair incorrectly granted format permission'
    foreach ($old in $goodBefore) {
        $current = File-Evidence $old.Path
        Assert-Smoke ($current.FileId -eq $old.FileId -and $current.MtimeUtc -eq $old.MtimeUtc -and $current.Sha256 -eq $old.Sha256) ('Healthy A file was rewritten: ' + $old.Path)
    }
    $offlineResult = Invoke-SmokeCli '05-local-partial-result' @('result',$partial.Payload.job_id,'--json')
    Assert-Smoke ($offlineResult.ExitCode -eq 0 -and $offlineResult.Payload.outcome -eq 'partial_success') 'Original local result was lost after repair'

    $killSource = Join-Path $testRoot 'kill-source'
    $killA = Join-Path $testRoot 'kill-a'
    $killB = Join-Path $testRoot 'kill-b'
    New-Item -ItemType Directory -Path $killSource, $killA, $killB -Force | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $killSource '00_small.bin'), $data)
    $largePath = Join-Path $killSource '10_large.bin'
    $stream = [IO.File]::Create($largePath)
    try { $stream.SetLength(536870929) } finally { $stream.Dispose() }
    $killArguments = @('offload','--src',$killSource,'--dst',$killA,'--dst',$killB,'--template','FixedAfterRestart','--hash','xxh3','--json')
    $script:ownedProcess = Start-Process -FilePath $Executable -ArgumentList ($killArguments | ForEach-Object { '"' + $_ + '"' }) -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $testRoot '06-killed.stdout.txt') -RedirectStandardError (Join-Path $testRoot '06-killed.stderr.txt')
    $observedPart = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $deadline -and !$script:ownedProcess.HasExited) {
        $observedPart = Get-ChildItem -LiteralPath $killA -Recurse -Force -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -like '.koalacopy.*.part' -and $_.Length -gt 16777216 } | Select-Object -First 1
        if ($observedPart) { break }
        Start-Sleep -Milliseconds 10
    }
    Assert-Smoke ($null -ne $observedPart -and !$script:ownedProcess.HasExited) 'Could not catch this test process while its temporary payload existed (length is preallocated, not completed bytes)'
    $killedPid = $script:ownedProcess.Id
    $script:ownedProcess.Kill()
    $script:ownedProcess.WaitForExit()
    $script:ownedProcess = $null
    $filesBeforeListing = @(Get-ChildItem -LiteralPath $killA, $killB -Recurse -Force -File | ForEach-Object { $_.FullName + '|' + $_.Length + '|' + $_.LastWriteTimeUtc.Ticks })
    $interrupted = Invoke-SmokeCli '07-interrupted-jobs' @('jobs','--json')
    Assert-Smoke ($interrupted.ExitCode -eq 0) 'Could not load interrupted jobs'
    $killJob = $interrupted.Payload | Where-Object { $_.config.source_path -eq $killSource } | Select-Object -First 1
    Assert-Smoke ($killJob.state -eq 'interrupted') 'Killed process was not classified as interrupted'
    $filesAfterListing = @(Get-ChildItem -LiteralPath $killA, $killB -Recurse -Force -File | ForEach-Object { $_.FullName + '|' + $_.Length + '|' + $_.LastWriteTimeUtc.Ticks })
    Assert-Smoke (($filesBeforeListing -join "`n") -eq ($filesAfterListing -join "`n")) 'Listing interrupted jobs changed media files'
    $resumed = Invoke-SmokeCli '08-resumed-after-kill' @('resume',$killJob.id,'--json')
    Assert-Smoke ($resumed.ExitCode -eq 0 -and $resumed.Payload.outcome -eq 'completed') 'Explicit recovery after process kill failed'
    Assert-Smoke ($resumed.Payload.safe_to_format -eq $false) 'Recovered task incorrectly granted format permission'
    Assert-Smoke ($resumed.Payload.queue_entry_id -eq $killJob.id) 'Process recovery changed queue identity'
    Assert-Smoke ($resumed.Payload.job_id -ne $killJob.last_attempt_id) 'Process recovery reused an old attempt'
    Assert-Smoke ($resumed.Payload.destinations[0].resolved_path.EndsWith('FixedAfterRestart')) 'Recovery changed frozen output directory'
    $summary = [pscustomobject]@{
        testRoot=$testRoot; checkedAtChina=[DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM-dd HH:mm:ss zzz')
        executable=$Executable; executableSha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
        partialOutcome=$partial.Payload.outcome; partialQueueId=$queueId; partialAttempt=$partial.Payload.job_id
        repairOutcome=$repair.Payload.outcome; repairAttempt=$repair.Payload.job_id; healthyFileIdsMtimesAndHashesPreserved=$true
        originalPartialResultRetained=$true; killedOwnedPid=$killedPid; observedPartAllocatedBytes=$observedPart.Length
        interruptedQueueId=$killJob.id; interruptedState=$killJob.state; listingDidNotWriteMedia=$true
        resumedOutcome=$resumed.Payload.outcome; resumedAttempt=$resumed.Payload.job_id; safeToFormat=$resumed.Payload.safe_to_format
    }
    $summary | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $testRoot 'summary.json') -Encoding utf8
    $summary | ConvertTo-Json -Depth 5
} finally {
    if ($script:ownedProcess -and !$script:ownedProcess.HasExited) { $script:ownedProcess.Kill(); $script:ownedProcess.WaitForExit() }
    [Environment]::SetEnvironmentVariable('KOALACOPY_STATE_DB', $priorState, 'Process')
}


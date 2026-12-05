param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\debug\koalacopy.exe'),
    [string]$TargetARoot = 'F:\',
    [string]$TargetBRoot = 'H:\',
    [string]$ExpectedTargetAModel = 'TOSHIBA External USB 3.0',
    [string]$ExpectedTargetASerial = $env:KOALACOPY_TARGET_A_SERIAL,
    [UInt64]$ExpectedTargetABytes = 1000204883968,
    [string]$ExpectedTargetBModel = 'Seagate BUP Slim GD',
    [string]$ExpectedTargetBSerial = $env:KOALACOPY_TARGET_B_SERIAL,
    [UInt64]$ExpectedTargetBBytes = 2000398933504,
    [switch]$SkipCardTopology
)
# RUN ONLY after the operator has prepared H: and reviewed these exact bindings.
# This script never formats, mounts, ejects, changes permissions, or requests elevation.
# It writes only C: synthetic fixtures/evidence and fresh UUID directories on F:/H:.
# G: is deliberately not used: it is an existing Google Drive mount on this machine.
# Existing media is neither traversed recursively nor hashed. Test artifacts are retained.
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($ExpectedTargetASerial) -or [string]::IsNullOrWhiteSpace($ExpectedTargetBSerial)) {
    throw 'Provide ExpectedTargetASerial and ExpectedTargetBSerial, or set KOALACOPY_TARGET_A_SERIAL and KOALACOPY_TARGET_B_SERIAL, to the reviewed hardware serials before running this test.'
}
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$runId = [guid]::NewGuid().ToString('N')
$testRoot = Join-Path ([IO.Path]::GetTempPath()) ('koalacopy-physical-targets-' + $runId)
$targetName = 'koalacopy-physical-test-' + $runId
$script:ownedRoots = @()
$script:workspaceCreated = $false
$priorState = [Environment]::GetEnvironmentVariable('KOALACOPY_STATE_DB', 'Process')

function Assert-Test([bool]$condition, [string]$message) {
    if (!$condition) { throw $message }
}
function Normalize-VolumeRoot([string]$path) {
    Assert-Test ($path -match '^[A-Za-z]:\\$') 'Targets must be explicit drive roots such as F:\ or H:\'
    $value = [IO.Path]::GetFullPath($path).ToUpperInvariant()
    Assert-Test ($value -notin @('C:\', 'E:\', 'G:\')) ('Protected/non-target volume: ' + $value)
    return $value
}
function Assert-NoReparse([string]$path) {
    $current = [IO.Path]::GetFullPath($path)
    while ($current) {
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            Assert-Test (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) ('Reparse point is not allowed: ' + $current)
        }
        $parent = [IO.Path]::GetDirectoryName($current.TrimEnd('\'))
        if (!$parent -or $parent -eq $current) { break }
        if ($parent -match '^[A-Za-z]:$') { $parent += '\' }
        $current = $parent
    }
}
function Assert-OwnedPath([string]$path) {
    $absolute = [IO.Path]::GetFullPath($path)
    $owned = @($script:ownedRoots | Where-Object {
        $root = [IO.Path]::GetFullPath($_).TrimEnd('\')
        $absolute.Equals($root, [StringComparison]::OrdinalIgnoreCase) -or
            $absolute.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)
    }).Count -gt 0
    Assert-Test $owned ('Mutation escaped this run: ' + $absolute)
    Assert-NoReparse $absolute
    return $absolute
}
function New-OwnedDirectory([string]$path) {
    $absolute = Assert-OwnedPath $path
    Assert-Test (!(Test-Path -LiteralPath $absolute)) ('Refusing to reuse a pre-existing directory: ' + $absolute)
    New-Item -ItemType Directory -Path $absolute | Out-Null
    Assert-NoReparse $absolute
}
function Write-NewBytes([string]$path, [byte[]]$bytes) {
    $absolute = Assert-OwnedPath $path
    $stream = [IO.File]::Open($absolute, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.Write($bytes, 0, $bytes.Length); $stream.Flush($true) } finally { $stream.Dispose() }
}
function Target-Binding([string]$root, [bool]$isSeagate) {
    Assert-NoReparse $root
    $parts = @(Get-Partition -DriveLetter $root.Substring(0,1) -ErrorAction Stop)
    Assert-Test ($parts.Count -eq 1) ('Drive root does not map to exactly one partition: ' + $root)
    $disks = @($parts[0] | Get-Disk -ErrorAction Stop)
    Assert-Test ($disks.Count -eq 1) ('Drive root does not map to exactly one disk: ' + $root)
    $disk = $disks[0]
    Assert-Test (!$disk.IsBoot -and !$disk.IsSystem -and !$disk.IsOffline -and !$disk.IsReadOnly) ('Target is boot/system/offline/read-only: ' + $root)
    Assert-Test ($disk.BusType.ToString() -eq 'USB') ('Target is not the authorized USB disk: ' + $root)
    if ($isSeagate) {
        Assert-Test ($disk.FriendlyName.Trim() -eq $ExpectedTargetBModel) 'H target model does not match the authorized Seagate'
        Assert-Test ($disk.SerialNumber.Trim() -eq $ExpectedTargetBSerial) 'H target serial does not match the authorized Seagate'
        Assert-Test ([UInt64]$disk.Size -eq $ExpectedTargetBBytes) 'H target capacity does not match the authorized Seagate'
        $volume = Get-Volume -DriveLetter $root.Substring(0,1) -ErrorAction Stop
        Assert-Test ($volume.FileSystemType.ToString() -eq 'NTFS') 'The prepared Seagate target must already be NTFS'
    } else {
        Assert-Test ($disk.FriendlyName.Trim() -eq $ExpectedTargetAModel) 'F target is not the existing authorized Toshiba'
        Assert-Test ($disk.SerialNumber.Trim() -eq $ExpectedTargetASerial) 'F target serial does not match the authorized Toshiba'
        Assert-Test ([UInt64]$disk.Size -eq $ExpectedTargetABytes) 'F target capacity does not match the authorized Toshiba'
    }
    # Used to detect remapping, never as independent-copy evidence.
    return [pscustomobject]@{
        root=$root; number=$disk.Number; path=$disk.Path; model=$disk.FriendlyName
        serial=$disk.SerialNumber; unique_id=$disk.UniqueId; size=[UInt64]$disk.Size
        partition_number=$parts[0].PartitionNumber; offset=[UInt64]$parts[0].Offset
        partition_size=[UInt64]$parts[0].Size; partition_guid=$parts[0].Guid
    }
}
function Assert-TargetBindings {
    $currentA = Target-Binding $TargetARoot $false
    $currentB = Target-Binding $TargetBRoot $true
    Assert-Test (($currentA | ConvertTo-Json -Compress) -ceq ($script:bindingA | ConvertTo-Json -Compress)) 'Toshiba drive/partition binding changed'
    Assert-Test (($currentB | ConvertTo-Json -Compress) -ceq ($script:bindingB | ConvertTo-Json -Compress)) 'Seagate drive/partition binding changed'
}
function Root-EntryMetadata([string]$root) {
    # Top-level metadata only; no recursion and no existing file content reads.
    return @(Get-ChildItem -LiteralPath $root -Force | Where-Object Name -ne $targetName | Sort-Object Name | ForEach-Object {
        [pscustomobject]@{ name=$_.Name; directory=$_.PSIsContainer; length=$(if ($_.PSIsContainer) { $null } else { $_.Length }); mtime=$_.LastWriteTimeUtc.Ticks; attributes=$_.Attributes.ToString() }
    })
}
function Invoke-TestCli([string]$name, [string[]]$arguments) {
    $stdout = Assert-OwnedPath (Join-Path $testRoot ($name + '.private.json'))
    $stderr = Assert-OwnedPath (Join-Path $testRoot ($name + '.private.stderr.txt'))
    & $Executable @arguments 2> $stderr | Set-Content -LiteralPath $stdout -Encoding utf8
    $exitCode = $LASTEXITCODE
    $raw = Get-Content -LiteralPath $stdout -Raw
    $payload = if ($raw -and $raw.Trim()) { $raw | ConvertFrom-Json } else { $null }
    Assert-Test ($null -ne $payload) ('CLI did not return JSON: ' + $name)
    return [pscustomobject]@{ ExitCode=$exitCode; Payload=$payload }
}
function Assert-Topology($result, [string]$description) {
    Assert-Test ($result.ExitCode -eq 0 -and $result.Payload.safe_to_format -eq $false -and $result.Payload.media_contents_read -eq $false) ($description + ' metadata-only topology query failed')
    Assert-Test ($result.Payload.device_topology.classification -eq 'known_local' -and @($result.Payload.device_topology.physical_device_ids).Count -gt 0) ($description + ' physical identity is unproven')
}
function Assert-StrictMhl($result, [string]$description) {
    Assert-Test ($result.ExitCode -eq 0 -and $result.Payload.strict_validation_passed -eq $true -and
        $result.Payload.validation_policy_version -eq 1 -and $result.Payload.checked_files -eq 3 -and
        @($result.Payload.mismatches).Count -eq 0) ($description + ' strict MHL verification failed')
}
function Assert-TwoCopies($result, [string]$description) {
    $report = $result.Payload
    Assert-Test ($result.ExitCode -eq 0 -and $report.outcome -eq 'completed') ($description + ' did not complete')
    Assert-Test ($report.source_scope_evidence.kind -eq 'directory') 'Synthetic directory was mistaken for a whole card'
    Assert-Test ($report.safe_to_format -eq $false -and $report.safety_decision.eligible -eq $false) 'Directory-source test must never grant format eligibility'
    Assert-Test ($report.safety_decision.policy_version -eq 1 -and $report.safety_decision.historical -eq $false -and
        $report.safety_decision.independent_verified_copies -eq 2) ($description + ' did not prove two independent verified copies')
    Assert-Test (@($report.destinations).Count -eq 2) 'Unexpected destination count'
    foreach ($destination in $report.destinations) {
        Assert-Test ($destination.outcome -eq 'completed' -and $destination.verification_status -eq 'readback_verified') 'A destination lacks current successful read-back evidence'
    }
    foreach ($destination in $report.safety_decision.destinations) {
        Assert-Test ($destination.complete_verified_copy -eq $true -and $destination.independent_of_source -eq $true -and
            $destination.counts_as_independent -eq $true -and $destination.mhl_status -eq 'valid') 'A target lacks independent/current/MHL evidence'
    }
}
function Assert-ResolvedTargets($report, [string]$subfolder) {
    $expected = @((Join-Path $targetA $subfolder), (Join-Path $targetB $subfolder))
    foreach ($i in 0..1) {
        $resolved = Assert-OwnedPath $report.destinations[$i].resolved_path
        Assert-Test ($resolved.Equals([IO.Path]::GetFullPath($expected[$i]), [StringComparison]::OrdinalIgnoreCase)) 'Resolved output escaped the exact test subfolder'
    }
}
function File-Evidence([string]$path) {
    $absolute = Assert-OwnedPath $path
    $file = Get-Item -LiteralPath $absolute -Force
    $identity = & fsutil file queryfileid $absolute 2>&1
    Assert-Test ($LASTEXITCODE -eq 0) ('Cannot independently query test file identity: ' + $absolute)
    $id = [regex]::Match(($identity -join ' '), '0x[0-9a-fA-F]+').Value
    Assert-Test (![string]::IsNullOrEmpty($id)) 'File identity output is unrecognized'
    return [pscustomobject]@{ path=$absolute; file_id=$id; length=$file.Length; mtime=$file.LastWriteTimeUtc.Ticks; sha256=(Get-FileHash -LiteralPath $absolute -Algorithm SHA256).Hash }
}

try {
    $TargetARoot = Normalize-VolumeRoot $TargetARoot
    $TargetBRoot = Normalize-VolumeRoot $TargetBRoot
    Assert-Test ($TargetARoot -ne $TargetBRoot) 'Targets must be different authorized volumes'
    Assert-Test ([IO.Path]::GetPathRoot($testRoot).ToUpperInvariant() -eq 'C:\') 'The synthetic workspace must be on C:'
    $targetA = Join-Path $TargetARoot $targetName
    $targetB = Join-Path $TargetBRoot $targetName
    $script:ownedRoots = @($testRoot, $targetA, $targetB)
    foreach ($path in $script:ownedRoots) {
        Assert-Test (!(Test-Path -LiteralPath $path)) ('A test directory already exists: ' + $path)
        Assert-NoReparse $path
    }
    $script:bindingA = Target-Binding $TargetARoot $false
    $script:bindingB = Target-Binding $TargetBRoot $true
    Assert-Test ($script:bindingA.number -ne $script:bindingB.number) 'Both targets resolve to the same Windows disk'
    New-OwnedDirectory $testRoot
    $script:workspaceCreated = $true
    $env:KOALACOPY_STATE_DB = Join-Path $testRoot 'isolated-state.db'
    $topologyA = Invoke-TestCli '01-toshiba-topology' @('topology', $TargetARoot, '--json')
    $topologyB = Invoke-TestCli '02-seagate-topology' @('topology', $TargetBRoot, '--json')
    Assert-Topology $topologyA 'Toshiba'; Assert-Topology $topologyB 'Seagate'
    $aliasesA = @($topologyA.Payload.device_topology.physical_device_ids)
    $aliasesB = @($topologyB.Payload.device_topology.physical_device_ids)
    Assert-Test (@($aliasesA | Where-Object { $aliasesB -contains $_ }).Count -eq 0) 'The two targets share a conservative physical group'
    if (!$SkipCardTopology) {
        $card = Invoke-TestCli '03-card-metadata-only' @('topology', 'E:\', '--json')
        Assert-Test ($card.ExitCode -eq 0 -and $card.Payload.media_contents_read -eq $false -and $card.Payload.safe_to_format -eq $false) 'Card metadata query read contents or claimed format permission'
    }
    Assert-TargetBindings
    $beforeA = @(Root-EntryMetadata $TargetARoot)
    $beforeB = @(Root-EntryMetadata $TargetBRoot)
    $beforeA | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $testRoot 'toshiba-root-before.private.json') -Encoding utf8
    $beforeB | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $testRoot 'seagate-root-before.private.json') -Encoding utf8
    New-OwnedDirectory $targetA; New-OwnedDirectory $targetB
    $marker = [Text.Encoding]::UTF8.GetBytes($runId)
    Write-NewBytes (Join-Path $targetA '.koalacopy-test-owner') $marker
    Write-NewBytes (Join-Path $targetB '.koalacopy-test-owner') $marker
    $source = Join-Path $testRoot 'source'; New-OwnedDirectory $source
    $files = @('00_clip.bin', '10_audio.bin', '20_sidecar.xml')
    $random = [Random]::new(92061)
    $clip = [byte[]]::new(2097169); $random.NextBytes($clip)
    $audio = [byte[]]::new(1048607); $random.NextBytes($audio)
    Write-NewBytes (Join-Path $source $files[0]) $clip
    Write-NewBytes (Join-Path $source $files[1]) $audio
    Write-NewBytes (Join-Path $source $files[2]) ([Text.Encoding]::UTF8.GetBytes('<metadata>synthetic physical-target test</metadata>'))
    $sourceHashes = @($files | ForEach-Object { [pscustomobject]@{ name=$_; sha256=(Get-FileHash -LiteralPath (Join-Path $source $_) -Algorithm SHA256).Hash } })

    $baseline = Invoke-TestCli '04-dual-physical-offload' @('offload','--src',$source,'--dst',$targetA,'--dst',$targetB,'--template','Baseline','--hash','xxh3,sha256','--json')
    Assert-TwoCopies $baseline 'Baseline dual physical transfer'; Assert-ResolvedTargets $baseline.Payload 'Baseline'
    Assert-Test ($baseline.Payload.performance.source_read_ahead_enabled -eq $true -and !$baseline.Payload.performance.source_read_ahead_fallback) 'Independent-device source read-ahead was not exercised'
    Assert-Test ($baseline.Payload.performance.source_io_bytes_read -eq $baseline.Payload.total_bytes -and $baseline.Payload.performance.final_source_recheck_bytes -eq $baseline.Payload.total_bytes) 'Prefetch and final source recheck byte accounting differs'
    foreach ($i in 0..1) {
        $resolved = $baseline.Payload.destinations[$i].resolved_path
        Assert-StrictMhl (Invoke-TestCli ('05-verify-baseline-' + $i) @('verify',$resolved,'--json')) ('Baseline target ' + $i)
        foreach ($item in $sourceHashes) {
            Assert-Test ((Get-FileHash -LiteralPath (Assert-OwnedPath (Join-Path $resolved $item.name)) -Algorithm SHA256).Hash -eq $item.sha256) 'Independent SHA256 check failed'
        }
    }

    Assert-TargetBindings
    $repairB = Join-Path $targetB 'RepairFixture'; New-OwnedDirectory $repairB
    $conflictPath = Join-Path $repairB $files[0]
    $badClip = [byte[]]$clip.Clone(); $badClip[0] = $badClip[0] -bxor 255
    Write-NewBytes $conflictPath $badClip
    $conflictBefore = File-Evidence $conflictPath
    $partial = Invoke-TestCli '06-isolated-target-b-conflict' @('offload','--src',$source,'--dst',$targetA,'--dst',$targetB,'--template','RepairFixture','--hash','xxh3,sha256','--json')
    Assert-Test ($partial.ExitCode -ne 0 -and $partial.Payload.outcome -eq 'partial_success') 'Conflict did not produce partial_success'
    Assert-ResolvedTargets $partial.Payload 'RepairFixture'
    Assert-Test ($partial.Payload.destinations[0].outcome -eq 'completed' -and $partial.Payload.destinations[1].outcome -ne 'completed') 'The healthy target was not isolated from target B failure'
    Assert-Test ($partial.Payload.safe_to_format -eq $false) 'Partial transfer claimed format permission'
    Assert-Test ($partial.Payload.performance.source_read_ahead_enabled -eq $true -and $partial.Payload.performance.source_read_ahead_fallback) 'Failed target did not exercise safe prefetch shutdown and synchronous fallback'
    Assert-Test ((File-Evidence $conflictPath).sha256 -eq $conflictBefore.sha256) 'Existing conflict file was overwritten'
    $healthyBefore = @($files | ForEach-Object { File-Evidence (Join-Path (Join-Path $targetA 'RepairFixture') $_) })
    $queueId = $partial.Payload.queue_entry_id
    Assert-Test (![string]::IsNullOrWhiteSpace($queueId)) 'Partial transfer lacks a durable queue ID'

    # The only deletion is the exact conflict fixture this run created. No recursive
    # deletion or cleanup occurs, and ownership/binding/content are checked again.
    Assert-TargetBindings
    Assert-Test ([IO.File]::ReadAllText((Assert-OwnedPath (Join-Path $targetB '.koalacopy-test-owner'))) -ceq $runId) 'Target B ownership marker changed'
    $currentConflict = File-Evidence $conflictPath
    Assert-Test ($currentConflict.file_id -eq $conflictBefore.file_id -and $currentConflict.sha256 -eq $conflictBefore.sha256) 'Conflict ownership/content changed before removal'
    Remove-Item -LiteralPath (Assert-OwnedPath $conflictPath) -ErrorAction Stop
    $repair = Invoke-TestCli '07-repair-only-target-b' @('resume',$queueId,'--target','2','--json')
    Assert-TwoCopies $repair 'Targeted repair'; Assert-ResolvedTargets $repair.Payload 'RepairFixture'
    Assert-Test ($repair.Payload.queue_entry_id -eq $queueId -and $repair.Payload.job_id -ne $partial.Payload.job_id) 'Repair lost stable queue identity or reused an attempt ID'
    foreach ($old in $healthyBefore) {
        $current = File-Evidence $old.path
        Assert-Test ($current.file_id -eq $old.file_id -and $current.length -eq $old.length -and $current.mtime -eq $old.mtime -and $current.sha256 -eq $old.sha256) 'Repair rewrote healthy Toshiba payload'
    }
    foreach ($i in 0..1) {
        Assert-StrictMhl (Invoke-TestCli ('08-verify-repaired-' + $i) @('verify',$repair.Payload.destinations[$i].resolved_path,'--json')) ('Repaired target ' + $i)
    }
    $history = Invoke-TestCli '09-original-partial-history' @('result',$partial.Payload.job_id,'--json')
    Assert-Test ($history.ExitCode -eq 0 -and $history.Payload.outcome -eq 'partial_success' -and $history.Payload.safe_to_format -eq $false -and $history.Payload.safety_decision.historical -eq $true) 'Historical partial report was lost or treated as a current safety guarantee'
    Assert-TargetBindings
    $afterA = @(Root-EntryMetadata $TargetARoot); $afterB = @(Root-EntryMetadata $TargetBRoot)
    Assert-Test (($beforeA | ConvertTo-Json -Depth 5 -Compress) -ceq ($afterA | ConvertTo-Json -Depth 5 -Compress)) 'Existing Toshiba root-entry metadata changed during the test'
    Assert-Test (($beforeB | ConvertTo-Json -Depth 5 -Compress) -ceq ($afterB | ConvertTo-Json -Depth 5 -Compress)) 'Existing Seagate root-entry metadata changed during the test'
    $summary = [pscustomobject]@{
        passed=$true; checked_at=[DateTimeOffset]::Now.ToString('o'); evidence_directory=$testRoot
        executable_sha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
        target_test_directories=@($targetA,$targetB); synthetic_files=$files.Count
        baseline_outcome=$baseline.Payload.outcome; baseline_independent_copies=$baseline.Payload.safety_decision.independent_verified_copies
        repair_outcome=$repair.Payload.outcome; repair_independent_copies=$repair.Payload.safety_decision.independent_verified_copies
        healthy_toshiba_file_ids_mtimes_hashes_preserved=$true; existing_root_entry_metadata_unchanged=$true
        strict_mhl_verifications=4; original_partial_history_retained=$true; source_scope='directory'; safe_to_format=$false
        note='No existing user file content was read or hashed. Only newly created test paths were written; artifacts are retained. Root-entry metadata checks do not claim a content audit of existing disks.'
    }
    $summary | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $testRoot 'summary.json') -Encoding utf8
    $summary | ConvertTo-Json -Depth 8
} catch {
    if ($script:workspaceCreated -and (Test-Path -LiteralPath $testRoot)) {
        [pscustomobject]@{ passed=$false; checked_at=[DateTimeOffset]::Now.ToString('o'); evidence_directory=$testRoot; error=$_.Exception.Message; artifacts_retained=$true } |
            ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Assert-OwnedPath (Join-Path $testRoot 'failure.json')) -Encoding utf8
    }
    throw
} finally {
    [Environment]::SetEnvironmentVariable('KOALACOPY_STATE_DB', $priorState, 'Process')
}

#requires -Version 7.0
[CmdletBinding()]
param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\release\koalacopy.exe'),
    [ValidatePattern('^[A-Za-z0-9_-]{1,48}$')][string]$Variant = 'candidate',
    [ValidateSet('F','H','F:\','H:\')][string[]]$Targets = @('F','H'),
    [int]$ExpectedFiles = 144,
    [UInt64]$ExpectedBytes = 7108055446,
    [switch]$ExtraVerify,
    [switch]$RequireReadAhead,
    [string]$ExpectedSourceSerial = $env:KOALACOPY_SOURCE_SERIAL,
    [string]$ExpectedTargetASerial = $env:KOALACOPY_TARGET_A_SERIAL,
    [string]$ExpectedTargetBSerial = $env:KOALACOPY_TARGET_B_SERIAL
)
# Authorized hardware only. E: is always a read-only source; F:/H: receive new UUID folders.
# No formatting, deletion, mounting, source mutation, overwrite or automatic cleanup.
# Set KOALACOPY_SOURCE_SERIAL and the selected KOALACOPY_TARGET_A_SERIAL / KOALACOPY_TARGET_B_SERIAL after reviewing the exact hardware bindings.
# Example: & ./scripts/test-copy-performance.ps1 -Executable ./target/hardware-validation/koalacopy-perf-baseline.exe -Variant baseline -Targets @('F','H')
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($ExpectedSourceSerial)) {
    throw 'Provide ExpectedSourceSerial or set KOALACOPY_SOURCE_SERIAL to the reviewed source serial before running this test.'
}
if (($Targets -contains 'F' -or $Targets -contains 'F:\') -and [string]::IsNullOrWhiteSpace($ExpectedTargetASerial)) {
    throw 'Provide ExpectedTargetASerial or set KOALACOPY_TARGET_A_SERIAL to the reviewed F: target serial before running this test.'
}
if (($Targets -contains 'H' -or $Targets -contains 'H:\') -and [string]::IsNullOrWhiteSpace($ExpectedTargetBSerial)) {
    throw 'Provide ExpectedTargetBSerial or set KOALACOPY_TARGET_B_SERIAL to the reviewed H: target serial before running this test.'
}
$sourceRoot = 'E:\'
$runId = [guid]::NewGuid().ToString('N')
$folderName = 'koalacopy-perf-' + $Variant + '-' + $runId
$evidenceRoot = Join-Path ([IO.Path]::GetTempPath()) $folderName
$subfolder = 'E_whole_card'
$priorState = [Environment]::GetEnvironmentVariable('KOALACOPY_STATE_DB', 'Process')
$script:checks = [Collections.Generic.List[object]]::new()
$script:ownedRoots = @($evidenceRoot)
$script:workspaceCreated = $false
$script:bindings = @{}
$script:metadataBefore = @{}
$script:report = $null
$script:transfer = $null
$script:extraResults = @()
$script:ioBefore = @()
$script:ioAfter = @()
$script:targetRoots = @()
$script:targetDirectories = @()
$script:exeHash = $null
$script:failure = $null
$script:passed = $false
$script:createdTargets = @()
$startedAt = [DateTimeOffset]::Now.ToString('o')
$mutex = [Threading.Mutex]::new($false, 'Local\koalacopy-copy-performance')
$leaseHeld = $false

function Check([bool]$Condition, [string]$Name) {
    $script:checks.Add([pscustomobject]@{ condition=$Name; passed=$Condition })
    if (!$Condition) { throw $Name }
}
function Assert-NoReparse([string]$Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        if (Test-Path -LiteralPath $current) {
            if (((Get-Item -LiteralPath $current -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw ('Reparse point is forbidden: ' + $current)
            }
        }
        $parent = [IO.Path]::GetDirectoryName($current.TrimEnd('\'))
        if (!$parent -or $parent -eq $current) { break }
        if ($parent -match '^[A-Za-z]:$') { $parent += '\' }
        $current = $parent
    }
}
function Owned-Path([string]$Path) {
    $absolute = [IO.Path]::GetFullPath($Path)
    $owned = @($script:ownedRoots | Where-Object {
        $root = [IO.Path]::GetFullPath($_).TrimEnd('\')
        $absolute.Equals($root, [StringComparison]::OrdinalIgnoreCase) -or
            $absolute.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)
    }).Count -gt 0
    if (!$owned) { throw ('Write escaped this run: ' + $absolute) }
    Assert-NoReparse $absolute
    return $absolute
}
function New-OwnedDirectory([string]$Path) {
    $absolute = Owned-Path $Path
    Check (!(Test-Path -LiteralPath $absolute)) ('Fresh directory: ' + $absolute)
    New-Item -ItemType Directory -Path $absolute -ErrorAction Stop | Out-Null
    Assert-NoReparse $absolute
}
function Write-NewText([string]$Path, [string]$Content) {
    $absolute = Owned-Path $Path
    $stream = [IO.File]::Open($absolute, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes($Content)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
}
function Write-NewJson([string]$Path, $Value) { Write-NewText $Path ($Value | ConvertTo-Json -Depth 40) }
function Device-Binding([string]$Root) {
    $expected = switch ($Root) {
        'E:\' { @{model='Generic MassStorageClass';serial=$ExpectedSourceSerial;size=[UInt64]124675686400;fs='exFAT'} }
        'F:\' { @{model='TOSHIBA External USB 3.0';serial=$ExpectedTargetASerial;size=[UInt64]1000204883968;fs='exFAT'} }
        'H:\' { @{model='Seagate BUP Slim GD';serial=$ExpectedTargetBSerial;size=[UInt64]2000398933504;fs='NTFS'} }
        default { throw 'Only E: source and authorized F:/H: targets are allowed.' }
    }
    Assert-NoReparse $Root
    $partitions = @(Get-Partition -DriveLetter $Root.Substring(0,1) -ErrorAction Stop)
    Check ($partitions.Count -eq 1) ('Exactly one partition mapped to ' + $Root)
    $disks = @($partitions[0] | Get-Disk -ErrorAction Stop)
    Check ($disks.Count -eq 1) ('Exactly one disk mapped to ' + $Root)
    $disk = $disks[0]
    $volume = Get-Volume -DriveLetter $Root.Substring(0,1) -ErrorAction Stop
    Check ($disk.FriendlyName.Trim() -ceq $expected.model -and $disk.SerialNumber.Trim() -ceq $expected.serial -and [UInt64]$disk.Size -eq $expected.size) ('Exact authorized model/serial/capacity: ' + $Root)
    Check (!$disk.IsBoot -and !$disk.IsSystem -and !$disk.IsOffline -and $disk.BusType.ToString() -eq 'USB') ('Non-system online USB device: ' + $Root)
    Check ($volume.FileSystemType.ToString() -ieq $expected.fs) ('Expected existing filesystem: ' + $Root)
    if ($Root -ne $sourceRoot) {
        Check (!$disk.IsReadOnly) ('Target is writable: ' + $Root)
        Check ([UInt64]$volume.SizeRemaining -gt ($ExpectedBytes + 268435456)) ('Target free space including report margin: ' + $Root)
    }
    # Disk number is only part of an exact remap detector, never independent-copy proof.
    return [pscustomobject]@{
        root=$Root; number=$disk.Number; path=$disk.Path; model=$disk.FriendlyName.Trim(); serial=$disk.SerialNumber.Trim()
        bytes=[UInt64]$disk.Size; unique_id=$disk.UniqueId; partition_number=$partitions[0].PartitionNumber
        partition_offset=[UInt64]$partitions[0].Offset; partition_bytes=[UInt64]$partitions[0].Size
        partition_guid=$partitions[0].Guid; volume_path=$volume.Path; filesystem=$volume.FileSystemType.ToString()
    }
}
function Check-Bindings {
    foreach ($root in @($sourceRoot) + $script:targetRoots) {
        $now = Device-Binding $root
        Check (($now | ConvertTo-Json -Compress) -ceq ($script:bindings[$root] | ConvertTo-Json -Compress)) ('Device/volume/partition binding unchanged: ' + $root)
    }
}
function Root-Metadata([string]$Root) {
    # Only existing top-level metadata; no recursive reads of unrelated target contents.
    return @(Get-ChildItem -LiteralPath $Root -Force -ErrorAction Stop | Where-Object Name -ne $folderName | Sort-Object Name | ForEach-Object {
        [pscustomobject]@{name=$_.Name;directory=$_.PSIsContainer;length=$(if ($_.PSIsContainer) {$null} else {$_.Length});mtime_ticks=$_.LastWriteTimeUtc.Ticks;attributes=$_.Attributes.ToString()}
    })
}
function OffShoot-IoSample {
    $before = @(Get-CimInstance Win32_Process -Filter "Name='OffShoot.exe' OR Name='Hedge.exe'" -ErrorAction Stop)
    if (!$before.Count) { return @() }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Milliseconds 2000
    $after = @(Get-CimInstance Win32_Process -Filter "Name='OffShoot.exe' OR Name='Hedge.exe'" -ErrorAction Stop)
    $watch.Stop()
    return @($after | ForEach-Object {
        $process = $_
        $old = @($before | Where-Object { $_.ProcessId -eq $process.ProcessId -and $_.CreationDate -eq $process.CreationDate })
        $readDelta = if ($old.Count -eq 1) { [decimal]$process.ReadTransferCount - [decimal]$old[0].ReadTransferCount } else { $null }
        $writeDelta = if ($old.Count -eq 1) { [decimal]$process.WriteTransferCount - [decimal]$old[0].WriteTransferCount } else { $null }
        [pscustomobject]@{pid=$process.ProcessId;name=$process.Name;seconds=$watch.Elapsed.TotalSeconds;read_bytes=$readDelta;write_bytes=$writeDelta;active_or_new=($null -eq $readDelta -or $readDelta -gt 1048576 -or $writeDelta -gt 1048576)}
    })
}
function Invoke-Cli([string]$Name, [string[]]$Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $Executable
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::new(); $process.StartInfo = $start
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try {
        if (!$process.Start()) { throw 'CLI process did not start.' }
        $outTask = $process.StandardOutput.ReadToEndAsync()
        $errTask = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        $watch.Stop()
        $exitCode = $process.ExitCode
        $stdout = $outTask.GetAwaiter().GetResult()
        $stderr = $errTask.GetAwaiter().GetResult()
    } finally { $watch.Stop(); $process.Dispose() }
    Write-NewText (Join-Path $evidenceRoot ($Name + '.private.json')) $stdout
    Write-NewText (Join-Path $evidenceRoot ($Name + '.private.stderr.log')) $stderr
    $payload = $null; $parseError = $null
    try { $payload = $stdout | ConvertFrom-Json -ErrorAction Stop } catch { $parseError=$_.Exception.Message }
    return [pscustomobject]@{exit_code=$exitCode;wall_seconds=$watch.Elapsed.TotalSeconds;payload=$payload;parse_error=$parseError;arguments=$Arguments}
}

try {
    try { $leaseHeld = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $leaseHeld = $true }
    Check $leaseHeld 'No other copy-performance runner holds the session mutex'
    Check ($Targets.Count -ge 1 -and $Targets.Count -le 2) 'One or two authorized targets requested'
    $script:targetRoots = @($Targets | ForEach-Object { $_.Substring(0,1).ToUpperInvariant() + ':\' })
    Check ((@($script:targetRoots | Select-Object -Unique)).Count -eq $script:targetRoots.Count) 'No duplicate targets'
    Check ($ExpectedFiles -gt 0 -and $ExpectedBytes -gt 0) 'Positive expected payload inventory'
    $Executable = (Resolve-Path -LiteralPath $Executable -ErrorAction Stop).Path
    Assert-NoReparse $Executable
    Check ([IO.Path]::GetPathRoot($Executable).ToUpperInvariant() -eq 'C:\') 'Executable is on C:, outside tested source/targets'
    Check ([IO.Path]::GetPathRoot($evidenceRoot).ToUpperInvariant() -eq 'C:\') 'Evidence and independent database are on C:'
    $script:exeHash = (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
    New-OwnedDirectory $evidenceRoot; $script:workspaceCreated = $true
    $env:KOALACOPY_STATE_DB = Join-Path $evidenceRoot 'isolated-state.db'
    Check (!(Test-Path -LiteralPath $env:KOALACOPY_STATE_DB)) 'No existing state database reused'
    $script:ioBefore = @(OffShoot-IoSample)
    Write-NewJson (Join-Path $evidenceRoot 'offshoot-io-before.json') $script:ioBefore
    Check (@($script:ioBefore | Where-Object active_or_new).Count -eq 0) 'No observed OffShoot bulk I/O before benchmark'
    foreach ($root in @($sourceRoot) + $script:targetRoots) {
        $script:bindings[$root] = Device-Binding $root
        $script:metadataBefore[$root] = @(Root-Metadata $root)
    }
    Check ((@($script:bindings.Values.number | Select-Object -Unique)).Count -eq (1 + $script:targetRoots.Count)) 'Source and targets map to distinct Windows disks'
    Write-NewJson (Join-Path $evidenceRoot 'bindings-before.private.json') $script:bindings
    Write-NewJson (Join-Path $evidenceRoot 'root-metadata-before.private.json') $script:metadataBefore
    $script:targetDirectories = @($script:targetRoots | ForEach-Object { Join-Path $_ $folderName })
    $script:ownedRoots += $script:targetDirectories
    Check-Bindings
    foreach ($directory in $script:targetDirectories) {
        New-OwnedDirectory $directory
        $script:createdTargets += $directory
        Write-NewText (Join-Path $directory '.koalacopy-performance-owner') $runId
        Check (!(Test-Path -LiteralPath (Join-Path $directory $subfolder))) 'Output subfolder does not exist'
    }
    $cliArguments = @('offload','--src',$sourceRoot)
    foreach ($directory in $script:targetDirectories) { $cliArguments += @('--dst',$directory) }
    # CLI hard-codes FullReadback; true MHL/report defaults are also made explicit.
    $cliArguments += @('--template',$subfolder,'--hash','xxh3','--mhl','--report-html','--json')
    Write-NewJson (Join-Path $evidenceRoot 'run-config.private.json') ([pscustomobject]@{
        executable=$Executable;executable_sha256=$script:exeHash;variant=$Variant;arguments=$cliArguments;state_db=$env:KOALACOPY_STATE_DB
        source_read_only=$true;expected_files=$ExpectedFiles;expected_bytes=$ExpectedBytes;extra_verify=[bool]$ExtraVerify
        defaults='CLI FullReadback; xxh3 requested, xxh128 added for standard ASC MHL; HTML and CSV enabled; WAL/FULL preserved'
    })
    Write-Host ('Benchmark evidence: ' + $evidenceRoot)
    $script:transfer = Invoke-Cli 'offload' $cliArguments
    $script:report = $script:transfer.payload
    Check ($script:transfer.exit_code -eq 0 -and $null -ne $script:report) 'CLI exited successfully with JSON report'
    $report = $script:report
    Check ($report.outcome -eq 'completed' -and $report.verification_status -eq 'readback_verified') 'Completed current full read-back outcome'
    Check ($report.verify_mode -eq 'Source + Destination Read-back') 'FullReadback mode retained'
    Check ($report.total_files -eq $ExpectedFiles -and $report.total_bytes -eq $ExpectedBytes -and @($report.files).Count -eq $ExpectedFiles) 'Expected full card file/byte inventory'
    Check ((@($report.algorithms | Sort-Object) -join ',') -eq 'xxh128,xxh3') 'Requested xxh3 plus required ASC MHL xxh128 only'
    Check ($report.source_path -eq $sourceRoot -and $report.source_scope_evidence.kind -eq 'whole_volume' -and $report.source_scope_evidence.complete_inventory -eq $true -and $report.source_scope_evidence.final_source_rechecked -eq $true) 'Complete whole-card scope and final source recheck'
    Check ($report.safety_decision.policy_version -eq 1 -and $report.safety_decision.historical -eq $false -and $report.safety_decision.local_evidence_persisted -eq $true) 'Current persisted policy-v1 evidence'
    Check ($report.safety_decision.independent_verified_copies -eq $script:targetRoots.Count) 'Independent verified copy count matches selected physical targets'
    $expectedSafe = $script:targetRoots.Count -eq 2
    Check ($report.safe_to_format -eq $expectedSafe -and $report.safety_decision.eligible -eq $expectedSafe) 'Format decision matches one-copy/two-copy policy at completion'
    Check ($report.delivery_status -eq 'completed' -and @($report.errors).Count -eq 0 -and @($report.delivery_errors).Count -eq 0) 'All required delivery artifacts completed without errors'
    if ($RequireReadAhead) {
        Check ($report.performance.source_read_ahead_enabled -eq $true -and !$report.performance.source_read_ahead_fallback) 'Source read-ahead enabled without fallback'
        Check ($report.performance.buffer_budget_bytes -eq 134217728 -and $report.performance.lookahead_window_bytes -eq 67108864 -and $report.performance.max_open_source_files -eq 2) 'Bounded shared source buffer and open file budgets'
        Check ($report.performance.source_io_bytes_read -eq $ExpectedBytes -and $report.performance.final_source_recheck_bytes -eq $ExpectedBytes) 'Copy read and final source recheck counted separately and completely'
        Check ($report.performance.file_processing_secs -gt 0 -and $report.performance.final_source_recheck_secs -gt 0) 'Copy and final source recheck timings recorded'
    }
    Check (@($report.destinations).Count -eq $script:targetRoots.Count -and @($report.safety_decision.destinations).Count -eq $script:targetRoots.Count) 'Expected destination evidence count'
    $preEpochFiles = 0
    foreach ($file in $report.files) {
        Check ($file.outcome -eq 'completed' -and $file.verification_status -eq 'readback_verified' -and @($file.destinations).Count -eq $script:targetRoots.Count) ('All target evidence present: ' + $file.rel_path)
        foreach ($item in $file.destinations) {
            Check ($item.outcome -eq 'completed' -and $item.verification_status -eq 'readback_verified' -and $item.verification_method -eq 'destination_readback' -and $item.cache_method -eq 'windows_no_buffering' -and $item.cache_bypassed -eq $true -and !$item.error) ('Current uncached target read-back: ' + $file.rel_path)
            Check ($item.job_id -eq $report.job_id -and $item.source_scope -eq $sourceRoot -and $item.source_identity -and $item.destination_identity -and $item.verified_at) ('Current attempt and object identities: ' + $file.rel_path)
            foreach ($algorithm in @('xxh3','xxh128')) {
                Check ($file.hashes.$algorithm -and $item.hashes.$algorithm -ceq $file.hashes.$algorithm) ('Matching ' + $algorithm + ': ' + $file.rel_path)
            }
        }
        $identity = $file.destinations[0].source_identity | ConvertFrom-Json
        if ($identity.modified_before_unix_epoch -eq $true) { $preEpochFiles++ }
    }
    Check ($preEpochFiles -gt 0) 'Pre-epoch source payload remains represented in actual evidence'
    for ($index=0; $index -lt $script:targetRoots.Count; $index++) {
        $expectedPath = [IO.Path]::GetFullPath((Join-Path $script:targetDirectories[$index] $subfolder))
        $destination = $report.destinations[$index]
        Check ((Owned-Path $destination.resolved_path).Equals($expectedPath,[StringComparison]::OrdinalIgnoreCase)) 'Exact new resolved output directory'
        Check ($destination.outcome -eq 'completed' -and $destination.verification_status -eq 'readback_verified' -and $destination.cache_bypassed -eq $true -and $destination.delivery_status -eq 'completed') 'Destination completed, uncached verified and delivered'
        $safety = $report.safety_decision.destinations[$index]
        Check ($safety.complete_verified_copy -eq $true -and $safety.independent_of_source -eq $true -and $safety.counts_as_independent -eq $true -and $safety.mhl_status -eq 'valid') 'Independent copy and internally validated MHL'
        foreach ($artifact in @($destination.mhl_manifest_path,$destination.html_report_path,(Join-Path $expectedPath '_koalacopy_reports\offload_A001.csv'))) {
            Check ($artifact -and (Test-Path -LiteralPath (Owned-Path $artifact) -PathType Leaf)) 'Required MHL/HTML/CSV artifact exists'
        }
    }
    Check-Bindings
    $metadataAfter = @{}
    foreach ($root in @($sourceRoot) + $script:targetRoots) {
        $metadataAfter[$root] = @(Root-Metadata $root)
        Check (($metadataAfter[$root] | ConvertTo-Json -Depth 5 -Compress) -ceq ($script:metadataBefore[$root] | ConvertTo-Json -Depth 5 -Compress)) ('Original top-level metadata unchanged: ' + $root)
    }
    Write-NewJson (Join-Path $evidenceRoot 'root-metadata-after.private.json') $metadataAfter
    $script:ioAfter = @(OffShoot-IoSample)
    Write-NewJson (Join-Path $evidenceRoot 'offshoot-io-after.json') $script:ioAfter
    Check (@($script:ioAfter | Where-Object active_or_new).Count -eq 0) 'No observed OffShoot bulk I/O after benchmark'
    Check ((Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash -ceq $script:exeHash) 'Executable hash unchanged during benchmark'
    if ($ExtraVerify) {
        for ($index=0; $index -lt $script:targetRoots.Count; $index++) {
            Check-Bindings
            $verification = Invoke-Cli ('extra-verify-' + $index) @('verify',$report.destinations[$index].resolved_path,'--json')
            $script:extraResults += $verification
            Check ($verification.exit_code -eq 0 -and $verification.payload.strict_validation_passed -eq $true -and $verification.payload.validation_policy_version -eq 1 -and $verification.payload.checked_files -eq $ExpectedFiles -and $verification.payload.verified_bytes -eq $ExpectedBytes -and @($verification.payload.mismatches).Count -eq 0) 'Optional extra strict MHL verification passed'
        }
    }
    $script:passed = $true
} catch {
    $script:failure = $_.Exception.Message
} finally {
    [Environment]::SetEnvironmentVariable('KOALACOPY_STATE_DB', $priorState, 'Process')
    if ($leaseHeld) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
}

$wallSeconds = if ($script:transfer) { $script:transfer.wall_seconds } else { $null }
$summary = [pscustomobject]@{
    schema_version=1;passed=$script:passed;failure=$script:failure;variant=$Variant;run_id=$runId;started_at=$startedAt;finished_at=[DateTimeOffset]::Now.ToString('o')
    executable=$Executable;executable_sha256=$script:exeHash;evidence_directory=$evidenceRoot;state_db=(Join-Path $evidenceRoot 'isolated-state.db')
    source=$sourceRoot;source_read_only=$true;targets=$script:targetRoots;created_target_directories=$script:createdTargets
    files=$script:report.total_files;bytes=$script:report.total_bytes;outcome=$script:report.outcome;verification_status=$script:report.verification_status
    independent_verified_copies=$script:report.safety_decision.independent_verified_copies;safe_to_format_at_completion=$script:report.safe_to_format
    final_source_rechecked=$script:report.source_scope_evidence.final_source_rechecked;source_manifest_digest=$script:report.source_scope_evidence.manifest_digest
    cache_methods=@($script:report.files.destinations.cache_method | Sort-Object -Unique)
    wall_seconds=$wallSeconds;wall_MB_per_second=$(if ($wallSeconds -gt 0 -and $script:report) { $script:report.total_bytes / $wallSeconds / 1000000 } else { $null })
    report_duration_seconds=$script:report.duration_secs;report_average_speed_mbps=$script:report.average_speed_mbps
    require_read_ahead=[bool]$RequireReadAhead;performance=$script:report.performance
    cli_exit_code=$script:transfer.exit_code;job_id=$script:report.job_id;queue_entry_id=$script:report.queue_entry_id
    extra_verify=[bool]$ExtraVerify;extra_verify_results=$script:extraResults;offshoot_io_before=$script:ioBefore;offshoot_io_after=$script:ioAfter
    conditions=$script:checks.ToArray()
    measurement_note='Wall time covers CLI Process.Start through process exit, including durable queue setup, transfer, sync, full read-back, final source checks and delivery. MB is 1000000 bytes; numerator is source payload once, even for two copies. Evidence serialization and optional extra verify are outside timing. Source cache state is uncontrolled; no cache flushing, media changes or directory deletion. OffShoot observations are pre/post samples, not continuous monitoring. Metadata preservation checks cover original top-level entries only; offload internally rechecks full source inventory and hashes. Format eligibility is evidence at job completion only; this script never formats.'
}
if ($script:workspaceCreated) { Write-NewJson (Join-Path $evidenceRoot 'summary.json') $summary }
$summary | ConvertTo-Json -Depth 40
if (!$script:passed) { throw ('Copy performance run failed: ' + $script:failure + '; evidence: ' + $evidenceRoot) }

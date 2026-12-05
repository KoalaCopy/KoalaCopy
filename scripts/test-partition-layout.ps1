param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\debug\koalacopy.exe'),
    [string[]]$Paths = @('C:\', 'E:\'),
    [string[]]$ExpectedConfirmedPaths = @(),
    [string[]]$ExpectedSingleVolumePaths = @()
)
# Metadata-only partition evidence probe. Never traverses files on a volume,
# changes partitions, mounts/ejects media, requests elevation or writes to media.
# Raw device aliases and partition GUIDs remain in this new local temp folder.
$ErrorActionPreference = 'Stop'
$Executable = (Resolve-Path -LiteralPath $Executable).Path
$outputRoot = Join-Path ([IO.Path]::GetTempPath()) ('koalacopy-partition-layout-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $outputRoot | Out-Null
function Path-Key([string]$Value) { [IO.Path]::GetFullPath($Value).TrimEnd('\', '/').ToUpperInvariant() }
$confirmedPaths = @($ExpectedConfirmedPaths | ForEach-Object { Path-Key $_ })
$singlePaths = @($ExpectedSingleVolumePaths | ForEach-Object { Path-Key $_ })
$results = @(); $failed = !$Paths.Count
foreach ($queryPath in $Paths) {
    $index = $results.Count + 1
    $payloads = @(); $exitCodes = @()
    foreach ($attempt in 1..2) {
        $stdout = Join-Path $outputRoot ('query-' + $index + '-' + $attempt + '.private.json')
        $stderr = Join-Path $outputRoot ('query-' + $index + '-' + $attempt + '.private.stderr.txt')
        & $Executable topology $queryPath --json 2> $stderr | Set-Content -LiteralPath $stdout -Encoding utf8
        $exitCodes += $LASTEXITCODE
        $payload = $null
        try { $payload = Get-Content -LiteralPath $stdout -Raw | ConvertFrom-Json }
        catch { $failed = $true }
        $payloads += $payload
    }
    $first = $payloads[0].device_topology; $second = $payloads[1].device_topology
    $layout = $first.partition_layout
    $protected = @($payloads | Where-Object { $_ -and $_.safe_to_format -eq $false -and $_.media_contents_read -eq $false }).Count -eq 2
    $stable = $layout -and $second.partition_layout -and
        (($layout | ConvertTo-Json -Depth 15 -Compress) -ceq ($second.partition_layout | ConvertTo-Json -Depth 15 -Compress)) -and
        $first.classification -ceq $second.classification -and $first.volume_id -ceq $second.volume_id -and
        $first.identity_method -ceq $second.identity_method -and $first.whole_device_volume -eq $second.whole_device_volume -and
        $first.is_system -eq $second.is_system -and
        (($first.physical_device_ids | ConvertTo-Json -Compress) -ceq ($second.physical_device_ids | ConvertTo-Json -Compress))
    $confirmed = $layout -and $layout.status -ceq 'confirmed' -and $layout.method -ceq 'windows_ioctl_query_only' -and
        $layout.complete -eq $true -and $layout.checked_twice -eq $true -and $layout.binding_verified -eq $true
    $expectsConfirmed = $confirmedPaths -contains (Path-Key $queryPath)
    $expectsSingle = $singlePaths -contains (Path-Key $queryPath)
    $single = $confirmed -and $layout.single_data_partition -eq $true -and $layout.partition_count -eq 1 -and
        @($layout.partitions).Count -eq 1 -and $first.whole_device_volume -eq $true -and $second.whole_device_volume -eq $true
    $passed = !@($exitCodes | Where-Object { $_ -ne 0 }).Count -and $protected -and $stable -and
        (!$expectsConfirmed -or $confirmed) -and (!$expectsSingle -or $single)
    if (!$passed) { $failed = $true }
    $results += [pscustomobject]@{
        path=$queryPath; exit_codes=$exitCodes; passed=[bool]$passed; repeated_layout_stable=[bool]$stable
        classification=$first.classification; partition_status=$layout.status; query_method=$layout.method
        partition_style=$layout.partition_style; partition_count=$layout.partition_count; partition_slots=$layout.partition_slots
        complete=$layout.complete; checked_twice=$layout.checked_twice; binding_verified=$layout.binding_verified
        single_data_partition=$layout.single_data_partition; whole_device_volume=$first.whole_device_volume; is_system=$first.is_system
        expected_confirmed=[bool]$expectsConfirmed; expected_single_volume=[bool]$expectsSingle
        error_code=$layout.error_code; safe_to_format=$payloads[0].safe_to_format; media_contents_read=$payloads[0].media_contents_read
    }
}
$queried = @($Paths | ForEach-Object { Path-Key $_ })
$missing = @(@($confirmedPaths + $singlePaths) | Select-Object -Unique | Where-Object { $queried -notcontains $_ })
if ($missing.Count) { $failed = $true }
$summary = [pscustomobject]@{
    checked_at=[DateTimeOffset]::Now.ToString('o'); evidence_directory=$outputRoot
    executable_sha256=(Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
    query_results=$results; missing_expected_paths=$missing; passed=(!$failed)
    note='Only read-only volume/device IOCTL metadata was queried. Confirmed layout is not backup verification or format permission.'
}
$summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $outputRoot 'summary.redacted.json') -Encoding utf8
$summary | ConvertTo-Json -Depth 10
if ($failed) { throw ('Partition evidence probe failed; private evidence is in ' + $outputRoot) }

param(
    [string]$Executable = (Join-Path $PSScriptRoot '..\target\debug\koalacopy.exe'),
    [string[]]$Paths,
    [string[]]$ExpectedKnownPaths,
    [switch]$InventoryOnly
)
# Read-only hardware inventory and metadata-only CLI topology queries.
# No filesystem traversal, media reads, eject, mount, partition, or write command.
# Raw serials, PnP IDs and topology aliases stay in the newly created local folder.
$ErrorActionPreference = 'Stop'
$outputRoot = Join-Path ([IO.Path]::GetTempPath()) ('koalacopy-topology-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $outputRoot | Out-Null
$inventory = [ordered]@{ captured_at=[DateTimeOffset]::Now.ToString('o'); errors=@() }
try { $inventory.disks = @(Get-Disk -ErrorAction Stop | Select-Object Number,FriendlyName,BusType,PartitionStyle,IsBoot,IsSystem,Size,OperationalStatus,UniqueId,SerialNumber,Path,Location) }
catch { $inventory.errors += 'Get-Disk: ' + $_.Exception.Message }
try { $inventory.physical_disks = @(Get-PhysicalDisk -ErrorAction Stop | Select-Object DeviceId,FriendlyName,BusType,MediaType,Size,HealthStatus,OperationalStatus,UniqueId,SerialNumber,PhysicalLocation) }
catch { $inventory.errors += 'Get-PhysicalDisk: ' + $_.Exception.Message }
try { $inventory.win32_disks = @(Get-CimInstance Win32_DiskDrive -ErrorAction Stop | Select-Object Index,Model,InterfaceType,MediaType,Size,PNPDeviceID,SerialNumber,FirmwareRevision,SCSIPort,SCSITargetId,SCSILogicalUnit) }
catch { $inventory.errors += 'Win32_DiskDrive: ' + $_.Exception.Message }
try { $inventory.partitions = @(Get-Partition -ErrorAction Stop | Select-Object DiskNumber,PartitionNumber,DriveLetter,Offset,Size,Type,GptType,IsBoot,IsSystem) }
catch { $inventory.errors += 'Get-Partition: ' + $_.Exception.Message }

$nodes = @{}; $chains = @(); $pnp = @()
foreach ($class in @('DiskDrive', 'USB', 'SDHost', 'SCSIAdapter')) {
    try { $pnp += @(Get-PnpDevice -PresentOnly -Class $class -ErrorAction Stop | Select-Object Class,FriendlyName,Status,InstanceId) }
    catch { $inventory.errors += ('PnP class ' + $class + ': ' + $_.Exception.Message) }
}
$inventory.pnp = $pnp
foreach ($disk in $inventory.win32_disks) {
    $cursor = $disk.PNPDeviceID; $seen = @{}; $chain = @()
    for ($depth = 0; $depth -lt 12 -and $cursor -and !$seen.ContainsKey($cursor); $depth++) {
        $seen[$cursor] = $true
        if (!$nodes.ContainsKey($cursor)) {
            $device = Get-PnpDevice -InstanceId $cursor -ErrorAction SilentlyContinue
            $properties = @(Get-PnpDeviceProperty -InstanceId $cursor -KeyName 'DEVPKEY_Device_Parent','DEVPKEY_Device_ContainerId','DEVPKEY_Device_LocationPaths','DEVPKEY_Device_EnumeratorName','DEVPKEY_Device_BusReportedDeviceDesc','DEVPKEY_Device_HardwareIds','DEVPKEY_Device_CompatibleIds' -ErrorAction SilentlyContinue)
            $nodes[$cursor] = [pscustomobject]@{ token=('node-' + ($nodes.Count + 1)); instance_id=$cursor; class=$device.Class; friendly_name=$device.FriendlyName; properties=$properties }
        }
        $node = $nodes[$cursor]; $chain += $node
        $cursor = ($node.properties | Where-Object KeyName -eq 'DEVPKEY_Device_Parent' | Select-Object -First 1).Data
    }
    $chains += [pscustomobject]@{ disk_number=$disk.Index; model=$disk.Model; nodes=$chain }
}
$inventory.chains = $chains
$inventory | ConvertTo-Json -Depth 18 | Set-Content -LiteralPath (Join-Path $outputRoot 'inventory.private.json') -Encoding utf8

function Get-TopologySignature($Topology) {
    if (!$Topology) { return $null }
    $aliases = [string[]]@($Topology.physical_device_ids | Where-Object { ![string]::IsNullOrWhiteSpace($_) })
    [Array]::Sort($aliases, [StringComparer]::Ordinal)
    [pscustomobject]@{ classification=$Topology.classification; aliases=$aliases;
        volume_id=$Topology.volume_id; identity_method=$Topology.identity_method } | ConvertTo-Json -Compress -Depth 4
}
function Get-PathKey([string]$Path) {
    [IO.Path]::GetFullPath($Path).TrimEnd('\', '/').ToUpperInvariant()
}
function Find-DeviceGroup([int[]]$Parents, [int]$Index) {
    while ($Parents[$Index] -ne $Index) { $Index = $Parents[$Index] }
    return $Index
}

$querySummaries = @(); $queryEvidence = @(); $queryFailed = $false
$expectedPaths = @($ExpectedKnownPaths | ForEach-Object { Get-PathKey $_ } | Select-Object -Unique)
$missingExpectedPaths = @()
if (!$InventoryOnly) {
    $Executable = (Resolve-Path -LiteralPath $Executable).Path
    if (!$Paths) {
        $Paths = @($inventory.partitions | Where-Object { $_.DriveLetter -and [int][char]$_.DriveLetter -ne 0 } |
            ForEach-Object { [string]$_.DriveLetter + ':\' } | Select-Object -Unique)
    }
    foreach ($queryPath in $Paths) {
        $index = $querySummaries.Count + 1
        $observations = @(); $exitCodes = @(); $protected = $true
        foreach ($attempt in 1..2) {
            $stdout = Join-Path $outputRoot ('topology-' + $index + '-' + $attempt + '.private.json')
            $stderr = Join-Path $outputRoot ('topology-' + $index + '-' + $attempt + '.private.stderr.txt')
            & $Executable topology $queryPath --json 2> $stderr | Set-Content -LiteralPath $stdout -Encoding utf8
            $exitCodes += $LASTEXITCODE
            $observation = $null
            try { $observation = Get-Content -LiteralPath $stdout -Raw | ConvertFrom-Json }
            catch { $queryFailed = $true }
            $protected = $protected -and $observation -and $observation.device_topology -and
                $observation.safe_to_format -eq $false -and $observation.media_contents_read -eq $false
            $observations += $observation
        }
        $payload = $observations[0]
        $stable = $observations[0] -and $observations[1] -and
            (Get-TopologySignature $observations[0].device_topology) -ceq (Get-TopologySignature $observations[1].device_topology)
        $expectedKnown = $expectedPaths -contains (Get-PathKey $queryPath)
        $knownPassed = !$expectedKnown -or ($observations[0].device_topology.classification -ceq 'known_local' -and
            $observations[1].device_topology.classification -ceq 'known_local')
        if (@($exitCodes | Where-Object { $_ -ne 0 }).Count -or !$protected -or !$stable -or !$knownPassed) { $queryFailed = $true }
        $queryEvidence += [pscustomobject]@{ path=$queryPath; observations=$observations }
        $querySummaries += [pscustomobject]@{
            path=$queryPath; exit_codes=$exitCodes; repeated_query_stable=[bool]$stable
            expected_known=[bool]$expectedKnown; expected_known_passed=[bool]$knownPassed
            classification=$payload.device_topology.classification
            identity_method=$payload.device_topology.identity_method
            alias_key_count=@($payload.device_topology.physical_device_ids | Where-Object { ![string]::IsNullOrWhiteSpace($_) }).Count
            whole_device_volume=$payload.device_topology.whole_device_volume
            is_system=$payload.device_topology.is_system
            safe_to_format=$payload.safe_to_format; media_contents_read=$payload.media_contents_read
        }
    }
    $queriedPaths = @($Paths | ForEach-Object { Get-PathKey $_ })
    $missingExpectedPaths = @($expectedPaths | Where-Object { $queriedPaths -notcontains $_ })
    if ($missingExpectedPaths.Count) { $queryFailed = $true }
}

# Every observation contributes aliases, including unknown devices and failed
# repeat comparisons. These keys only merge groups; they never grant known status.
$parents = [int[]]@(for ($i = 0; $i -lt $queryEvidence.Count; $i++) { $i })
$owners = [Collections.Generic.Dictionary[string,int]]::new([StringComparer]::Ordinal)
for ($i = 0; $i -lt $queryEvidence.Count; $i++) {
    foreach ($observation in $queryEvidence[$i].observations) {
        foreach ($alias in $observation.device_topology.physical_device_ids) {
            if ([string]::IsNullOrWhiteSpace($alias)) { continue }
            if ($owners.ContainsKey($alias)) {
                $left = Find-DeviceGroup $parents $owners[$alias]
                $right = Find-DeviceGroup $parents $i
                $parents[$right] = $left
            }
            $owners[$alias] = $i
        }
    }
}
$knownRelationships = @()
for ($i = 0; $i -lt $querySummaries.Count; $i++) {
    if ($querySummaries[$i].classification -cne 'known_local' -or !$querySummaries[$i].repeated_query_stable) { continue }
    for ($j = $i + 1; $j -lt $querySummaries.Count; $j++) {
        if ($querySummaries[$j].classification -cne 'known_local' -or !$querySummaries[$j].repeated_query_stable) { continue }
        $knownRelationships += [pscustomobject]@{ left_path=$querySummaries[$i].path; right_path=$querySummaries[$j].path;
            same_device_group=((Find-DeviceGroup $parents $i) -eq (Find-DeviceGroup $parents $j)) }
    }
}
$summary = [pscustomobject]@{
    evidence_directory=$outputRoot; checked_at=[DateTimeOffset]::Now.ToString('o'); inventory_only=[bool]$InventoryOnly
    disks=@($inventory.disks | Select-Object Number,FriendlyName,BusType,Size,IsBoot,IsSystem)
    pnp_class_counts=@($pnp | Group-Object Class | Select-Object Name,Count)
    # Tokens demonstrate common ancestry without printing serial-bearing PnP IDs.
    disk_ancestor_tokens=@($chains | ForEach-Object { [pscustomobject]@{ disk_number=$_.disk_number;
        ancestors=@($_.nodes | ForEach-Object { [pscustomobject]@{ token=$_.token; class=$_.class; enumerator=($_.instance_id -split '\\')[0] } }) } })
    query_results=$querySummaries; known_volume_relationships=$knownRelationships
    missing_expected_paths=$missingExpectedPaths; query_failed=$queryFailed; inventory_error_count=$inventory.errors.Count
    note='alias_key_count is the number of evidence aliases, never a physical-disk count. This test neither reads media nor validates backup/format eligibility.'
}
$summary | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $outputRoot 'summary.redacted.json') -Encoding utf8
$summary | ConvertTo-Json -Depth 10
if ($queryFailed) { throw ('One or more metadata-only topology queries failed; private evidence is in ' + $outputRoot) }

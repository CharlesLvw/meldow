# Embedded in the installed agent and the MSI cleanup action. The agent
# supplies fixed action and installation literals and constructs SettingsXml.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
$env:PATH = [Environment]::SystemDirectory + ';' + $PSHOME
[Environment]::CurrentDirectory = [Environment]::SystemDirectory
Set-Location -LiteralPath ([Environment]::SystemDirectory)

$version = '26.12.3'
$archiveHash = '9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066'
$infHash = '2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9'
$signer = '3CF8CF26D8BA266C3A483AB7D26D4A818E317D76'
$marker = 'HKLM:\SOFTWARE\MeldowTest\DisplayDriver'
$programFiles = [Environment]::GetFolderPath('ProgramFiles')
$root = Join-Path $programFiles 'Meldow Test'
$agent = Join-Path $root 'meldow-agent.exe'
$bundle = Join-Path $root 'DisplayDriver\VirtualDisplayDriver-x64.Driver.Only.zip'
$infDirectory = Join-Path ([Environment]::GetFolderPath('Windows')) 'INF'
$store = Join-Path ([Environment]::SystemDirectory) 'DriverStore\FileRepository'
$configuration = 'C:\VirtualDisplayDriver'
$ownerFile = Join-Path $configuration '.meldow-owner'
$settingsFile = Join-Path $configuration 'vdd_settings.xml'
$taskPath = '\Meldow Test'
$taskAcl = 'D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGX;;;BU)'
$admins = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')

function Assert-Protected($path) {
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Reparse point' }
    $acl = Get-Acl -LiteralPath $path
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $admins) { throw 'Unexpected owner' }
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $admins -and
            !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ([int]$rule.FileSystemRights -band 0x500D0156)) { throw 'Unprotected path' }
    }
}

function New-ProtectedDirectory($path) {
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)(A;OICI;GRGX;;;LS)(A;OICI;GRGX;;;NS)')
    [void][IO.Directory]::CreateDirectory($path, $acl)
    Assert-Protected $path
}

function Get-Receipt {
    if (Test-Path -LiteralPath $marker) { Get-ItemProperty -LiteralPath $marker }
}

function Test-Receipt($record) {
    # Never pass a free-form registry value to a privileged tool. A missing
    # published INF is repairable, a reused oem#.inf name is someone else's.
    if (!$record -or $record.InstallDir -ne $root -or $record.DirectoryOwned -ne 1 -or
        $record.OwnerId -cnotmatch '^[a-f0-9]{32}$' -or $record.PublishedName -notmatch '^oem[0-9]+\.inf$' -or
        $record.Archive -ne $archiveHash -or $record.InfHash -ne $infHash) { return $false }
    $published = Join-Path $infDirectory $record.PublishedName
    if ((Test-Path -LiteralPath $published) -and (Get-FileHash -LiteralPath $published).Hash -ne $infHash) {
        return $false
    }
    if (Test-Path -LiteralPath $configuration) {
        Assert-Protected $configuration
        if (!(Test-Path -LiteralPath $ownerFile -PathType Leaf)) { return $false }
        Assert-Protected $ownerFile
        if ((Get-Item -LiteralPath $ownerFile -Force).Length -ne 32 -or
            [IO.File]::ReadAllText($ownerFile) -cne $record.OwnerId) { return $false }
        if (Test-Path -LiteralPath $settingsFile) { Assert-Protected $settingsFile }
    }
    return $true
}

function Get-DisplayDevices {
    # Includes disabled adapters. Devices installed with a different enumerator
    # can still advertise the same hardware ID.
    $filter = "PNPClass='Display' OR Service='MttVDD' OR DeviceID LIKE 'ROOT\\MTTVDD\\%' OR DeviceID LIKE 'SWD\\MeldowTestDisplay\\%'"
    Get-CimInstance -ClassName Win32_PnPEntity -Filter $filter -OperationTimeoutSec 4 | Where-Object {
        $_.Present -ne $false -and ($_.Service -eq 'MttVDD' -or $_.HardwareID -contains 'Root\MttVDD' -or
            $_.HardwareID -contains 'MttVDD' -or $_.DeviceID -like 'ROOT\MTTVDD\*' -or
            $_.DeviceID -like 'SWD\MeldowTestDisplay\*')
    }
}

function Test-Missing($failure) {
    for ($ex = $failure; $ex; $ex = $ex.InnerException) {
        if ($ex.HResult -in @(-2147024894, -2147024893)) { return $true }
    }
    return $false
}

function Get-TaskFolder {
    try { $scheduler.GetFolder($taskPath) }
    catch { if (!(Test-Missing $_.Exception)) { throw } }
}

function Get-DisplayTask($folder, $name) {
    if (!$folder) { return }
    try { $folder.GetTask($name) }
    catch { if (!(Test-Missing $_.Exception)) { throw } }
}

function Test-Task($task, $mode, $id) {
    if (!$task) { return $false }
    $definition = $task.Definition
    $exec = $definition.Actions.Item(1)
    if ($definition.RegistrationInfo.Source -ne "MeldowTest.DisplayDriver.$id" -or
        $definition.Principal.LogonType -ne 5 -or $definition.Actions.Count -ne 1 -or
        $exec.Type -ne 0 -or $exec.Path -ne $agent -or $exec.Arguments -cne "display-driver $mode" -or
        $exec.WorkingDirectory -ne $root) { return $false }
    $sid = $definition.Principal.UserId
    if ($sid -ne 'S-1-5-18') { $sid = ([Security.Principal.NTAccount]$sid).Translate([Security.Principal.SecurityIdentifier]).Value }
    if ($sid -ne 'S-1-5-18') { return $false }
    $acl = [Security.AccessControl.RawSecurityDescriptor]::new($task.GetSecurityDescriptor(4))
    $canRun = $false
    foreach ($ace in $acl.DiscretionaryAcl) {
        if ($ace.AceType -ne 'AccessAllowed' -or $ace.SecurityIdentifier.Value -in $admins) { continue }
        if ($ace.AccessMask -band 0x500D0156) { return $false }
        if ($ace.SecurityIdentifier.Value -eq 'S-1-5-32-545' -and ($ace.AccessMask -band 0x20000020)) { $canRun = $true }
    }
    return $canRun
}

function Add-DisplayTask($folder, $mode, $id) {
    $task = $scheduler.NewTask(0)
    $task.RegistrationInfo.Source = "MeldowTest.DisplayDriver.$id"
    $task.Principal.UserId = 'S-1-5-18'
    $task.Principal.LogonType = 5
    $task.Principal.RunLevel = 1
    $task.Settings.DisallowStartIfOnBatteries = $false
    $task.Settings.StopIfGoingOnBatteries = $false
    $task.Settings.MultipleInstances = 2
    $task.Settings.ExecutionTimeLimit = 'PT0S'
    $task.Settings.Enabled = $false
    if ($mode -eq 'off') {
        $task.Settings.ExecutionTimeLimit = 'PT1M'
        [void]$task.Triggers.Create(8)
    }
    $exec = $task.Actions.Create(0)
    $exec.Path = $agent
    $exec.Arguments = "display-driver $mode"
    $exec.WorkingDirectory = $root
    # TASK_CREATE only. Never replace an existing action with the same name.
    $name = if ($mode -eq 'on') { 'DisplayDriverOn' } else { 'DisplayDriverOff' }
    $folder.RegisterTaskDefinition($name, $task, 2, 'S-1-5-18', $null, 5, $taskAcl)
}

function Get-DriverState($record, $folder) {
    if ($record -and !(Test-Receipt $record)) { return 'unmanaged' }
    if (Test-Path -LiteralPath 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver') { return 'unmanaged' }
    $packages = [IO.Directory]::GetDirectories($store, 'mttvdd.inf_*')
    $on = Get-DisplayTask $folder 'DisplayDriverOn'
    $off = Get-DisplayTask $folder 'DisplayDriverOff'
    if (!$record) {
        if ((Test-Path -LiteralPath $configuration) -or $packages.Length -or $on -or $off) { return 'unmanaged' }
        if (@(Get-DisplayDevices).Count) { return 'unmanaged' }
        return 'not_installed'
    }
    if ($packages.Length -gt 1 -or ($on -and !(Test-Task $on 'on' $record.OwnerId)) -or
        ($off -and !(Test-Task $off 'off' $record.OwnerId))) { return 'unmanaged' }
    foreach ($device in Get-DisplayDevices) {
        if ($device.DeviceID -notlike 'SWD\MeldowTestDisplay\*' -or $device.DeviceID -ne $record.ActiveInstance) {
            return 'unmanaged'
        }
    }
    if ($record.Version -ne $version) { return 'version_mismatch' }
    if (!$on.Enabled -or !$off.Enabled -or !(Test-Path -LiteralPath $settingsFile -PathType Leaf) -or
        !$packages.Length -or !(Test-Path -LiteralPath (Join-Path $infDirectory $record.PublishedName))) {
        return 'not_loaded'
    }
    return 'installed'
}

function Invoke-Pnp([string]$arguments, [int]$timeout) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = Join-Path ([Environment]::SystemDirectory) 'pnputil.exe'
    $start.WorkingDirectory = [Environment]::SystemDirectory
    $start.Arguments = $arguments
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($start)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit($timeout)) {
            $process.Kill()
            [void]$process.WaitForExit(2000)
            throw 'PnP timeout'
        }
        if (($process.ExitCode -band 0xFFFF) -eq 1223) { throw [OperationCanceledException]::new() }
        if ($process.ExitCode -notin @(0, 3010)) { throw 'PnP failed' }
    } finally { $process.Dispose() }
}

function Get-PublishedInf {
    # Compare bytes, not localized PnPUtil messages.
    foreach ($file in [IO.DirectoryInfo]::new($infDirectory).GetFiles('oem*.inf')) {
        if ($file.Length -eq 4132 -and $file.Name -match '^oem[0-9]+\.inf$' -and
            (Get-FileHash -LiteralPath $file.FullName).Hash -eq $infHash) { $file.Name }
    }
}

function Remove-Package($name) {
    if ($name -notmatch '^oem[0-9]+\.inf$') { throw 'Invalid package receipt' }
    $published = Join-Path $infDirectory $name
    if (!(Test-Path -LiteralPath $published)) { return }
    if ((Get-FileHash -LiteralPath $published).Hash -ne $infHash) { throw 'Different package' }
    # Do not force removal or detach any device. PnP must refuse an in-use package.
    Invoke-Pnp "/delete-driver $name" 10000
    if (Test-Path -LiteralPath $published) { throw 'Package still in use' }
}

function Remove-Configuration($id) {
    if (!(Test-Path -LiteralPath $configuration)) { return }
    Assert-Protected $configuration
    Assert-Protected $ownerFile
    if ([IO.File]::ReadAllText($ownerFile) -cne $id) { throw 'Different configuration owner' }
    if (Test-Path -LiteralPath $settingsFile) {
        Assert-Protected $settingsFile
        [IO.File]::Delete($settingsFile)
    }
    [IO.File]::Delete($ownerFile)
    # Never recursively remove a shared location or any file we did not create.
    if (![IO.Directory]::GetFileSystemEntries($configuration).Length) { [IO.Directory]::Delete($configuration) }
}

function Install-Display($record, $folder) {
    if (!$SettingsXml -or $SettingsXml.Length -gt 65536) { throw 'Missing display configuration' }
    foreach ($path in @($programFiles, $root, $agent, (Join-Path $root 'DisplayDriver'), $bundle)) {
        Assert-Protected $path
    }
    if ((Get-FileHash -LiteralPath $bundle).Hash -ne $archiveHash) { throw 'Wrong driver archive' }
    if (@(Get-DisplayDevices).Count) { throw 'A display driver is active' }
    $owned = if ($record) { $record.OwnerId } else { [Guid]::NewGuid().ToString('N') }
    $createdFolder = $false
    $createdTasks = @()
    $createdConfig = $false
    $newPackage = $false
    $published = $null
    $stage = 'C:\MeldowDisplay-' + [Guid]::NewGuid().ToString('N')
    New-ProtectedDirectory $stage
    try {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $package = Join-Path $stage 'driver'
        [IO.Compression.ZipFile]::ExtractToDirectory($bundle, $package)
        $catalog = Join-Path $package 'MttVDD.cat'
        $inf = Join-Path $package 'MttVDD.inf'
        $signature = Get-AuthenticodeSignature -LiteralPath $catalog
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $signer -or
            (Get-FileHash -LiteralPath $inf).Hash -ne $infHash) { throw 'Driver integrity failure' }
        $existing = @(Get-PublishedInf)
        if ($existing.Count) {
            if (!$record -or $existing.Count -ne 1 -or $record.PublishedName -ne $existing[0]) {
                throw 'Foreign display package'
            }
            $published = $existing[0]
        } else {
            # Stage only. Windows handles its own publisher consent. A monitor
            # is created later by the on task and only for a live session.
            Invoke-Pnp ('/add-driver "' + $inf + '"') 75000
            $staged = @(Get-PublishedInf)
            if ($staged.Count -ne 1) { throw 'Could not identify the staged package' }
            $published = $staged[0]
            $newPackage = $true
        }

        $pending = Join-Path $stage 'configuration'
        New-ProtectedDirectory $pending
        $xml = Join-Path $pending 'vdd_settings.xml'
        [IO.File]::WriteAllText($xml, $SettingsXml, [Text.UTF8Encoding]::new($false))
        if (!$folder) {
            $folder = $scheduler.GetFolder('\').CreateFolder($taskPath, $taskAcl)
            $createdFolder = $true
        }
        foreach ($mode in 'on','off') {
            $name = if ($mode -eq 'on') { 'DisplayDriverOn' } else { 'DisplayDriverOff' }
            $task = Get-DisplayTask $folder $name
            if (!$task) {
                $task = Add-DisplayTask $folder $mode $owned
                $createdTasks += $name
            } elseif (!$record) { throw 'Foreign task' }
            if (!(Test-Task $task $mode $owned)) { throw 'Invalid task configuration' }
        }
        if (!(Test-Path -LiteralPath $configuration)) {
            [IO.File]::WriteAllText((Join-Path $pending '.meldow-owner'), $owned, [Text.Encoding]::ASCII)
            # An atomic same-volume move refuses an intervening file, junction
            # or directory. No unprotected location is ever used for writes.
            [IO.Directory]::Move($pending, $configuration)
            $createdConfig = $true
        } elseif ($record -and (Test-Receipt $record)) {
            # Do not write into an existing file or follow any of its links.
            if (Test-Path -LiteralPath $settingsFile) {
                [IO.File]::Replace($xml, $settingsFile, (Join-Path $stage 'previous.xml'))
            } else { [IO.File]::Move($xml, $settingsFile) }
        } else { throw 'Foreign configuration' }

        if (!$record) { [void](New-Item -Path $marker -Force) }
        $values = @{Version=$version; PublishedName=$published; InstallDir=$root; Archive=$archiveHash;
            InfHash=$infHash; OwnerId=$owned}
        foreach ($pair in $values.GetEnumerator()) {
            [void](New-ItemProperty -LiteralPath $marker -Name $pair.Key -Value $pair.Value -PropertyType String -Force)
        }
        [void](New-ItemProperty -LiteralPath $marker -Name 'DirectoryOwned' -Value 1 -PropertyType DWord -Force)
        [void](New-ItemProperty -LiteralPath $marker -Name 'FolderOwned' -Value ([int]($createdFolder -or $record.FolderOwned)) -PropertyType DWord -Force)
        foreach ($name in 'DisplayDriverOff','DisplayDriverOn') {
            $task = $folder.GetTask($name)
            $task.Enabled = $true
        }
    } catch {
        $problem = $_
        foreach ($name in $createdTasks) { $folder.DeleteTask($name, 0) }
        if ($createdFolder -and !$folder.GetTasks(1).Count -and !$folder.GetFolders(0).Count) {
            $scheduler.GetFolder('\').DeleteFolder($taskPath, 0)
        }
        if ($newPackage) { Remove-Package $published }
        if ($createdConfig) { Remove-Configuration $owned }
        elseif ([IO.File]::Exists((Join-Path $stage 'previous.xml'))) {
            [IO.File]::Replace((Join-Path $stage 'previous.xml'), $settingsFile, $null)
        }
        if (!$record -and (Test-Path -LiteralPath $marker)) { Remove-Item -LiteralPath $marker }
        throw $problem
    } finally {
        # Only the unpredictable, ACL-protected staging directory is recursive.
        [IO.Directory]::Delete($stage, $true)
    }
}

function Remove-InactiveDisplay($record) {
    # Closing the software-device handle unplugs the monitor. Windows can
    # still keep its non-present device node and refuse to delete the INF.
    $instance = $record.LastInstance
    if (!$instance) { return }
    if ($instance -notmatch '^SWD\\MeldowTestDisplay\\[A-Za-z0-9_.&-]+$') { throw 'Invalid device receipt' }
    $path = Join-Path 'HKLM:\SYSTEM\CurrentControlSet\Enum' $instance
    if (!(Test-Path -LiteralPath $path)) { return }
    $device = Get-ItemProperty -LiteralPath $path
    # The UMDF service name can differ from the hardware ID. Require the
    # saved software instance, display class, hardware and published INF.
    if ($device.HardwareID -notcontains 'MttVDD' -or
        $device.ClassGUID -ne '{4d36e968-e325-11ce-bfc1-08002be10318}' -or
        $device.Driver -notmatch '^\{4d36e968-e325-11ce-bfc1-08002be10318\}\\[0-9]+$') {
        throw 'Device belongs to another driver'
    }
    $key = Join-Path 'HKLM:\SYSTEM\CurrentControlSet\Control\Class' $device.Driver
    $driver = Get-ItemProperty -LiteralPath $key
    if ($driver.InfPath -ne $record.PublishedName) { throw 'Device package changed' }
    Invoke-Pnp ('/remove-device "' + $instance + '"') 10000
    if (Test-Path -LiteralPath $path) { throw 'Device removal incomplete' }
}

function Uninstall-Display($record, $folder) {
    $on = Get-DisplayTask $folder 'DisplayDriverOn'
    $off = Get-DisplayTask $folder 'DisplayDriverOff'
    foreach ($task in $on, $off) {
        if (!$task) { continue }
        $task.Enabled = $false
        if ($task.State -in @(2, 4)) { $task.Stop(0) }
    }
    # Stopping the task drops the handle. PnP removes the device asynchronously.
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (@(Get-DisplayDevices).Count) {
        if ($timer.ElapsedMilliseconds -gt 8000) { throw 'Display still in use' }
        Start-Sleep -Milliseconds 150
    }
    if (!(Test-Receipt $record)) { throw 'Driver ownership changed' }
    Remove-InactiveDisplay $record
    Remove-Package $record.PublishedName
    if ($on) { $folder.DeleteTask('DisplayDriverOn', 0) }
    if ($off) { $folder.DeleteTask('DisplayDriverOff', 0) }
    if ($folder -and $record.FolderOwned -eq 1 -and !$folder.GetTasks(1).Count -and !$folder.GetFolders(0).Count) {
        $scheduler.GetFolder('\').DeleteFolder($taskPath, 0)
    }
    Remove-Configuration $record.OwnerId
    Remove-Item -LiteralPath $marker
}

try {
    if (![Environment]::Is64BitProcess -or $Action -notin @('install', 'uninstall', 'status')) { throw 'Invalid action' }
    if ($Cleanup -and $Action -ne 'uninstall') { throw 'Invalid cleanup action' }
    if (!$Cleanup -and $InstallDir.TrimEnd('\') -ne $root) { throw 'Wrong installation directory' }
    if ($Cleanup -and !(Get-Receipt)) { 'not_installed'; exit 0 }
    $scheduler = New-Object -ComObject Schedule.Service
    $scheduler.Connect()
    if ($Action -eq 'status') { Get-DriverState (Get-Receipt) (Get-TaskFolder); exit 0 }
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator required' }
    $mutex = [Threading.Mutex]::new($false, 'Global\MeldowTestDisplayInstaller')
    if (!$mutex.WaitOne(0)) { throw 'Another operation is pending' }
    try {
        $record = Get-Receipt
        $folder = Get-TaskFolder
        $state = Get-DriverState $record $folder
        if ($state -eq 'unmanaged') { 'unmanaged'; exit 2 }
        if ($Action -eq 'install') {
            if ($state -ne 'installed' -or [IO.File]::ReadAllText($settingsFile) -cne $SettingsXml) {
                Install-Display $record $folder
            }
            'installed'
        } else {
            if ($record) { Uninstall-Display $record $folder }
            'not_installed'
        }
    } finally { $mutex.ReleaseMutex(); $mutex.Dispose() }
    exit 0
} catch [OperationCanceledException] {
    'cancelled'
    exit 3
} catch {
    'error'
    exit 1
}

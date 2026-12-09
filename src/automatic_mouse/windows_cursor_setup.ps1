$ErrorActionPreference = 'Stop'
$state = '@STATE@'
$failed = Join-Path $state '@SETUP_FAILED@'
$ready = Join-Path $state '@SETUP_READY@'
$sampled = Join-Path $state '@READY@'
$fault = Join-Path $state '@FAULT@'
try {
    [void][IO.Directory]::CreateDirectory($state)
    [IO.File]::Delete($failed)
    [IO.File]::Delete($ready)
    [IO.File]::Delete($fault)
    $root = [Environment]::GetFolderPath('CommonApplicationData')
    $dir = Join-Path $root '@DIR@'
    $file = Join-Path $dir '@EXECUTABLE@'
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $trusted = @($user.Value, 'S-1-5-18', 'S-1-5-32-544')
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($user)
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($id in $trusted) {
        $sid = [Security.Principal.SecurityIdentifier]::new($id)
        $rule = [Security.AccessControl.FileSystemAccessRule]::new(
            $sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
        $acl.AddAccessRule($rule)
    }
    $folder = [IO.Directory]::CreateDirectory($dir, $acl)
    $permissions = $folder.GetAccessControl()
    if (($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        !$permissions.AreAccessRulesProtected -or
        $permissions.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $user.Value -or
        ($permissions.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) |
            Where-Object { $_.AccessControlType -eq 'Allow' -and $_.IdentityReference.Value -notin $trusted })) {
        throw 'The Hub cursor launcher directory is not private.'
    }

    if ([IO.File]::Exists($file) -and ([IO.File]::GetAttributes($file) -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The Hub cursor launcher is a redirected file.'
    }
    if (@REBUILD@ -or ![IO.File]::Exists($file)) {
        $source = @'
@SOURCE@
'@
        $temp = Join-Path $dir ([Guid]::NewGuid().ToString('N') + '.exe')
        $backup = "$temp.bak"
        try {
            Add-Type -TypeDefinition $source -OutputAssembly $temp -OutputType WindowsApplication
            if ([IO.File]::Exists($file)) { [IO.File]::Replace($temp, $file, $backup) }
            else { [IO.File]::Move($temp, $file) }
        } finally { [IO.File]::Delete($temp); [IO.File]::Delete($backup) }
    }
    $encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($root)).TrimEnd('=').Replace('+', '-').Replace('/', '_')
    $body = "root_$encoded"
    $auth = [Security.Cryptography.HMACSHA256]::new([Convert]::FromBase64String('@KEY@'))
    try {
        $sig = [BitConverter]::ToString($auth.ComputeHash([Text.Encoding]::ASCII.GetBytes($body))).Replace('-', '')
        [IO.File]::WriteAllBytes((Join-Path $state "${body}_$sig.root"), [byte[]]@())
    } finally { $auth.Dispose() }
    $apps = '@APPS_FILE@'
    $start = [Diagnostics.ProcessStartInfo]::new($file, "verify $apps".TrimEnd())
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (!$process.WaitForExit(8000)) {
            $process.Kill()
            throw 'The Hub cursor launcher timed out.'
        }
        if ($process.ExitCode -ne 0 -or [IO.File]::Exists($fault) -or ![IO.File]::Exists($sampled)) {
            throw 'The Hub cursor launcher did not produce a usable sample.'
        }
        [IO.File]::WriteAllBytes($ready, [byte[]]@())
    } finally { $process.Dispose() }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    try { [IO.File]::WriteAllBytes($failed, [byte[]]@()) } catch { }
}
exit 0

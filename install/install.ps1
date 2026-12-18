# pearl installer for Windows (Windows PowerShell 5.1 and PowerShell 7).
#
#   irm https://raw.githubusercontent.com/pcrlnd/pearl/main/install/install.ps1 | iex
#
# Downloads the latest GitHub release and verifies its SHA-256. While it works
# it shows "Installing pearl X..." with cycling dots (only on a real console;
# redirected output gets the line once).
# Installs into %LOCALAPPDATA%\Programs\pearl (override the folder with the
# PEARL_INSTALL_DIR environment variable) and adds that folder to the user PATH
# (the machine PATH is never touched). An existing install is replaced (update).

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # the progress bar makes downloads very slow in 5.1
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }

$Repo = 'pcrlnd/pearl'
$Api = "https://api.github.com/repos/$Repo/releases/latest"

# ---- helpers ----------------------------------------------------------------

function Format-PathEntry([string]$Entry) {
    # expand %VARS%, trim spaces, quotes and trailing backslashes
    $e = [Environment]::ExpandEnvironmentVariables($Entry.Trim()).Trim('"')
    return $e.TrimEnd('\')
}

# Returns the new PATH string with $InstallDir added, or $null when it is
# already there (case-insensitive, trailing backslashes ignored).
function Get-PathWithDir([string]$CurrentPath, [string]$InstallDir) {
    $want = Format-PathEntry $InstallDir
    $entries = @()
    if ($CurrentPath) { $entries = @($CurrentPath.Split(';') | Where-Object { $_.Trim() -ne '' }) }
    foreach ($e in $entries) {
        if ((Format-PathEntry $e) -ieq $want) { return $null }
    }
    $base = ''
    if ($CurrentPath) { $base = $CurrentPath.TrimEnd(';') }
    if ($base) { return $base + ';' + $InstallDir.TrimEnd('\') }
    return $InstallDir.TrimEnd('\')
}

# Adds $InstallDir to the PATH value stored under the registry key $KeyPath
# (the user environment key). Reads the raw value so %VAR% entries stay
# unexpanded, and keeps REG_EXPAND_SZ. Returns $true when it changed it.
function Add-DirToRegistryPath([string]$KeyPath, [string]$InstallDir) {
    $raw = ''
    $kind = $null
    if (Test-Path -LiteralPath $KeyPath) {
        $key = Get-Item -LiteralPath $KeyPath
        $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        try { $kind = $key.GetValueKind('Path') } catch { $kind = $null }
    } else {
        New-Item -Path $KeyPath -Force | Out-Null
    }
    $new = Get-PathWithDir $raw $InstallDir
    if ($null -eq $new) { return $false }
    $type = 'ExpandString'
    if ($kind -eq [Microsoft.Win32.RegistryValueKind]::String -and $new -notmatch '%') { $type = 'String' }
    Set-ItemProperty -LiteralPath $KeyPath -Name 'Path' -Value $new -Type $type
    return $true
}

# Tells running programs (Explorer) that the environment changed. Each call
# sends WM_SETTINGCHANGE.
function Send-EnvironmentChange {
    [Environment]::SetEnvironmentVariable('PEARL_INSTALL_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('PEARL_INSTALL_REFRESH', $null, 'User')
}

# ---- colors: same palette as pearl (none with NO_COLOR or redirected output) --
# bold cyan = pearl/commands, bold yellow = file names and paths, green = success,
# dark gray = details, white on red = ERROR.
$script:Esc = [string][char]27
$script:UseColor = $false
$script:UseAnsi = $false
try {
    if (-not [Environment]::GetEnvironmentVariable('NO_COLOR') -and -not [Console]::IsOutputRedirected) {
        $script:UseColor = $true
        if ($PSVersionTable.PSVersion.Major -ge 6 -or $Host.UI.SupportsVirtualTerminal) { $script:UseAnsi = $true }
    }
} catch { }

# Segments are @(text, style) pairs; styles: plain, bold-cyan, bold-yellow,
# green, gray, error.
function Get-Ansi([string]$Style) {
    $e = $script:Esc
    switch ($Style) {
        'bold-cyan'   { return "$e[1;36m" }
        'bold-yellow' { return "$e[1;33m" }
        'green'       { return "$e[32m" }
        'gray'        { return "$e[38;5;240m" }
        'error'       { return "$e[38;5;231;41m" }
        default       { return '' }
    }
}

function Write-Segments($Segments, [switch]$NoNewline) {
    foreach ($seg in $Segments) {
        $text = [string]$seg[0]
        $style = [string]$seg[1]
        if ($text -eq '') { continue }
        if (-not $script:UseColor -or $style -eq 'plain') {
            Write-Host $text -NoNewline
        } elseif ($script:UseAnsi) {
            Write-Host ((Get-Ansi $style) + $text + $script:Esc + '[0m') -NoNewline
        } else {
            switch ($style) {
                'bold-cyan'   { Write-Host $text -NoNewline -ForegroundColor Cyan }
                'bold-yellow' { Write-Host $text -NoNewline -ForegroundColor Yellow }
                'green'       { Write-Host $text -NoNewline -ForegroundColor Green }
                'gray'        { Write-Host $text -NoNewline -ForegroundColor DarkGray }
                'error'       { Write-Host $text -NoNewline -ForegroundColor White -BackgroundColor DarkRed }
                default       { Write-Host $text -NoNewline }
            }
        }
    }
    if (-not $NoNewline) { Write-Host '' }
}

# "Installing pearl X..." line with cycling dots. Animated only on a console
# (rewritten with a carriage return); otherwise printed once.
$script:SpinOpen = $false
$script:SpinTag = ''
$script:SpinN = 3
$script:SpinWatch = $null

function Write-Spin([int]$N) {
    $dots = ('.' * $N).PadRight(3)
    Write-Segments @(@("`r", 'plain'), @('Installing ', 'plain'), @($script:SpinTag, 'bold-cyan'), @($dots, 'plain')) -NoNewline
}

function Start-Spin([string]$Tag) {
    $script:SpinTag = $Tag
    if ($script:UseColor) {
        $script:SpinOpen = $true
        $script:SpinN = 1
        $script:SpinWatch = [Diagnostics.Stopwatch]::StartNew()
        Write-Spin 1
    } else {
        Write-Segments @(@('Installing ', 'plain'), @($Tag, 'bold-cyan'), @('...', 'plain'))
    }
}

# advance the dots when enough time has passed
function Step-Spin {
    if (-not $script:SpinOpen) { return }
    if ($script:SpinWatch.ElapsedMilliseconds -lt 330) { return }
    $script:SpinWatch.Restart()
    $script:SpinN = ($script:SpinN % 3) + 1
    Write-Spin $script:SpinN
}

function Stop-Spin {
    if (-not $script:SpinOpen) { return }
    Write-Spin 3
    Write-Host ''
    $script:SpinOpen = $false
}

# Downloads $Url to $File without blocking the dots.
function Get-FileWithSpin([string]$Url, [string]$File) {
    Add-Type -AssemblyName System.Net.Http
    $client = New-Object System.Net.Http.HttpClient
    try {
        $client.Timeout = [TimeSpan]::FromMinutes(30)
        [void]$client.DefaultRequestHeaders.TryAddWithoutValidation('User-Agent', 'pearl-installer')
        $task = $client.GetByteArrayAsync($Url)
        try {
            while (-not $task.Wait(100)) { Step-Spin }
            $bytes = $task.Result
        } catch {
            $ex = $_.Exception
            while ($ex.InnerException -and ($ex -is [AggregateException] -or $ex -is [System.Management.Automation.MethodInvocationException])) { $ex = $ex.InnerException }
            throw "Download failed: $Url ($($ex.Message))"
        }
        [IO.File]::WriteAllBytes($File, $bytes)
    } finally {
        $client.Dispose()
    }
}

function Invoke-Install {
    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is not set.' }
    if ($env:PEARL_INSTALL_DIR) {
        $installDir = [IO.Path]::GetFullPath($env:PEARL_INSTALL_DIR)
    } else {
        $installDir = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'Programs\pearl'))
    }

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'pearl needs a 64-bit Windows.' }

    $name = 'pearl.exe'
    $dest = Join-Path $installDir $name
    $updating = Test-Path -LiteralPath $dest
    if ($updating) {
        Write-Segments @(@('pearl is already installed in ', 'plain'), @($installDir, 'bold-yellow'), @(', updating.', 'plain'))
    }

    # ---- release ------------------------------------------------------------
    $release = Invoke-RestMethod -Uri $Api -Headers @{ 'User-Agent' = 'pearl-installer' } -UseBasicParsing
    $tag = $release.tag_name
    if (-not $tag) { throw 'Could not read the release version from the GitHub API (rate limited? try again later).' }
    Start-Spin "pearl $tag"

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('pearl-install-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    try {
        $asset = @($release.assets | Where-Object { $_.name -eq $name })[0]
        if (-not $asset) { throw "Release $tag has no asset named '$name'." }
        $digest = [string]$asset.digest
        if ($digest -notmatch '^sha256:([0-9a-fA-F]{64})$') { throw "Release $tag lists no SHA-256 digest for '$name'." }
        $want = $Matches[1]
        $file = Join-Path $tmp $name
        Get-FileWithSpin $asset.browser_download_url $file
        Step-Spin
        $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
        if ($got -ine $want) { throw "SHA-256 mismatch for $name (expected $want, got $got); nothing was installed." }
        Step-Spin

        New-Item -ItemType Directory -Path $installDir -Force | Out-Null
        $part = $dest + '.new'
        $old = $dest + '.old'
        try {
            Copy-Item -LiteralPath $file -Destination $part -Force
            if (Test-Path -LiteralPath $dest) {
                # a running exe cannot be overwritten but can be renamed aside
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
                Move-Item -LiteralPath $dest -Destination $old -Force
            }
            Move-Item -LiteralPath $part -Destination $dest -Force
        } catch {
            Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
            if ((Test-Path -LiteralPath $old) -and -not (Test-Path -LiteralPath $dest)) {
                Move-Item -LiteralPath $old -Destination $dest -Force -ErrorAction SilentlyContinue
            }
            throw "Could not write $dest. Is it running? Close pearl and run the installer again. ($($_.Exception.Message))"
        }
        Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    # ---- PATH ---------------------------------------------------------------
    if (Add-DirToRegistryPath 'HKCU:\Environment' $installDir) {
        Send-EnvironmentChange
        $pathSegs = @(@('Added ', 'plain'), @($installDir, 'bold-yellow'), @(' to the user ', 'plain'), @('PATH', 'bold-yellow'), @('. Open a new terminal to use it.', 'plain'))
    } else {
        $pathSegs = @(@($installDir, 'bold-yellow'), @(' is already on the user ', 'plain'), @('PATH', 'bold-yellow'), @('.', 'plain'))
    }
    $newSession = Get-PathWithDir $env:Path $installDir
    if ($null -ne $newSession) { $env:Path = $newSession }
    Stop-Spin

    # ---- summary ------------------------------------------------------------
    Write-Host ''
    if ($updating) { Write-Segments @(, @('Updated:', 'green')) } else { Write-Segments @(, @('Installed:', 'green')) }
    Write-Segments @(@('  File:     ', 'gray'), @($dest, 'bold-yellow'))
    Write-Segments (@(, @('  PATH:     ', 'gray')) + $pathSegs)
    $ver = $null
    try { $ver = (& $dest -v 2>$null | Select-Object -First 1) } catch { }
    if ($ver) { Write-Segments @(@('  Version:  ', 'gray'), @([string]$ver, 'bold-cyan')) }
    Write-Host ''
    Write-Segments @(@('run ', 'plain'), @('pearl -h', 'bold-cyan'), @(' to get started', 'plain'))
}

$isFile = [bool]$PSCommandPath
try {
    Invoke-Install
} catch {
    if ($script:SpinOpen) { Write-Host ''; $script:SpinOpen = $false }
    Write-Segments @(@('ERROR:', 'error'), @(" $($_.Exception.Message)", 'plain'))
    # never "exit" under iex: it would close the user's terminal
    if ($isFile) { exit 1 }
}

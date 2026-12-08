# Run on an unlocked Windows test desktop after building the portable package.
param([string]$Bundle = (Join-Path $PSScriptRoot '..\..\dist\direct\LoomDesk-Windows-x64'),
      [string]$CaptureDirectory)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes,System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class DesktopTestWin {
 [DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent,IntPtr after,IntPtr cls,string name);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd,out int process);
 [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr parent,int id);
 [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr hwnd,int msg,IntPtr wp,IntPtr lp,uint flags,uint timeout,out IntPtr result);
 [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd,IntPtr hdc,uint flags);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd,out Rect rect);
 public struct Rect { public int Left,Top,Right,Bottom; }
}
'@
$Bundle=(Resolve-Path $Bundle).Path
$fixture=(New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ("loomdesk-gui-"+[guid]::NewGuid()))).FullName
function Wait-For($operation,$label) {
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while($timer.Elapsed.TotalSeconds -lt 28){
        $value=& $operation
        if($value){return $value}
        Start-Sleep -Milliseconds 90
    }
    throw "Timed out waiting for $label"
}
function Start-Desktop($profile){
    $info=New-Object Diagnostics.ProcessStartInfo
    $info.FileName=Join-Path $Bundle 'LoomDesk Desktop.exe'
    $info.Arguments='--state-dir "'+(Join-Path $fixture $profile)+'"'
    $info.UseShellExecute=$false
    [Diagnostics.Process]::Start($info)
}
function Control($proc,$id){
    $proc.Refresh()
    if($proc.MainWindowHandle -eq [IntPtr]::Zero){return}
    $root=[Windows.Automation.AutomationElement]::FromHandle($proc.MainWindowHandle)
    $prop=[Windows.Automation.AutomationElement]::AutomationIdProperty
    $root.FindFirst([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.PropertyCondition]::new($prop,$id))
}
function Find-Control($proc,$id){Wait-For {Control $proc $id} $id}
function Invoke-Control($proc,$id){
    $b=Wait-For { $node=Control $proc $id; if($node -and $node.Current.IsEnabled){$node} } $id
    $b.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function Set-Value($proc,$id,$value){
    (Find-Control $proc $id).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).SetValue($value)
}
function Screenshot($proc,$file){
    if(!$CaptureDirectory){return}
    $null=New-Item -ItemType Directory -Force $CaptureDirectory
    $rect=New-Object DesktopTestWin+Rect
    $null=[DesktopTestWin]::GetWindowRect($proc.MainWindowHandle,[ref]$rect)
    $bmp=[Drawing.Bitmap]::new($rect.Right-$rect.Left,$rect.Bottom-$rect.Top)
    $g=[Drawing.Graphics]::FromImage($bmp)
    $dc=$g.GetHdc()
    try{if(![DesktopTestWin]::PrintWindow($proc.MainWindowHandle,$dc,2)){throw "Capture failed"}}finally{$g.ReleaseHdc($dc);$g.Dispose()}
    try{$bmp.Save((Join-Path $CaptureDirectory $file),[Drawing.Imaging.ImageFormat]::Png)}finally{$bmp.Dispose()}
}
function Native-Window($title,$parentId){
    $last=[IntPtr]::Zero
    while($true){
        $last=[DesktopTestWin]::FindWindowEx([IntPtr]::Zero,$last,[IntPtr]::Zero,$title)
        if($last -eq [IntPtr]::Zero){return}
        $owner=0
        $null=[DesktopTestWin]::GetWindowThreadProcessId($last,[ref]$owner)
        $process=Get-CimInstance Win32_Process -Filter "ProcessId=$owner"
        if($process.ParentProcessId -eq $parentId){return $last}
    }
}
function Native-Click($parent,$id){
    $handle=[DesktopTestWin]::GetDlgItem($parent,$id)
    $reply=[IntPtr]::Zero
    if($handle -eq [IntPtr]::Zero -or [DesktopTestWin]::SendMessageTimeout($handle,245,[IntPtr]::Zero,[IntPtr]::Zero,2,2000,[ref]$reply) -eq [IntPtr]::Zero){throw "Could not click native button $id"}
}
$sharing=$null;$viewing=$null
try{
    $sharing=Start-Desktop 'host'
    $viewing=Start-Desktop 'viewer'
    foreach($p in $sharing,$viewing){
        $null=Wait-For { $b=Control $p CreateInvitation;if($b -and $b.Current.IsEnabled){$b} } 'initialized GUI'
        if(Control $p HostAddress){throw 'Manual address visible before opening Advanced'}
        Invoke-Control $p Advanced
        # Keep this repeatable test on the local interfaces; never alter the developer's gateway.
        (Find-Control $p MapPort).GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern).Toggle()
        Invoke-Control $p Advanced
    }
    Screenshot $sharing 'loomdesk-dark.png'
    Invoke-Control $sharing Theme
    Invoke-Control $sharing Sidebar
    Start-Sleep -Milliseconds 150
    Screenshot $sharing 'loomdesk-light.png'
    Invoke-Control $sharing NavSettings
    $null=Find-Control $sharing Monitor
    Screenshot $sharing 'loomdesk-settings.png'
    Invoke-Control $sharing NavConnect
    foreach($scenario in 'first contact','return invitation','recent PC'){
        $reverse=$scenario -eq 'return invitation'
        if($scenario -eq 'recent PC'){
            $remembered=(Get-Content -Raw -LiteralPath (Join-Path $fixture 'host\desktop.json') | ConvertFrom-Json).recent[0]
            Invoke-Control $sharing NavRecentPCs
            Invoke-Control $sharing ("Invite-"+$remembered.fingerprint)
        }else{Invoke-Control $sharing CreateInvitation}
        $code=(Find-Control $sharing OutgoingInvitation).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
        if($scenario -ne 'recent PC' -and (!$code.StartsWith('LD2-') -or $code.Length -gt 404)){throw 'Unexpected first contact invitation'}
        if($scenario -eq 'recent PC' -and !$code.StartsWith('LDP2-')){throw 'Recent invitation was not encrypted for its viewer'}
        if($reverse){
            # Keep the real host identity and token, but substitute one closed loopback route.
            $b64=$code.Substring(4).Replace('-','+').Replace('_','/')
            $bytes=[Convert]::FromBase64String($b64.PadRight([int]([Math]::Ceiling($b64.Length/4.0)*4),'='))
            $raw=[byte[]]($bytes[0..52]+@(4,127,0,0,1,0,1))
            $code='LD2-'+[Convert]::ToBase64String($raw).TrimEnd('=').Replace('+','-').Replace('/','_')
        }
        Set-Value $viewing Invitation $code
        Invoke-Control $viewing Join
        if($reverse){
            $reply=(Find-Control $viewing OutgoingInvitation).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
            if(!$reply.StartsWith('LDR2-')){throw 'Missing protected return invitation'}
            Invoke-Control $sharing ShowReturn
            Set-Value $sharing ReturnCode $reply
            Invoke-Control $sharing ConnectBack
        }
        $panel=Wait-For {Native-Window 'LoomDesk | Access request' $sharing.Id} 'host approval'
        Native-Click $panel 101
        $null=Wait-For { $b=Control $viewing Status;if($b -and $b.Current.Name -like 'Connected to*'){$b} } 'first rendered frame'
        $panel=Wait-For {Native-Window 'LoomDesk | Sharing this monitor' $sharing.Id} 'approved sharing'
        Native-Click $panel 102
        foreach($p in $sharing,$viewing){
            $null=Wait-For { $b=Control $p Status;if($b -and $b.Current.Name -eq 'Session ended.'){$b} } 'local stop'
        }
    }
    foreach($profile in 'host','viewer'){
        $saved=Get-Content -Raw -LiteralPath (Join-Path $fixture "$profile\desktop.json")
        if($saved.Contains('LD2-') -or ($saved | ConvertFrom-Json).recent.Count -ne 1){throw "Invalid recent history for $profile"}
    }
    $savedHost=Get-Content -Raw -LiteralPath (Join-Path $fixture 'host\desktop.json') | ConvertFrom-Json
    if(!$savedHost.collapsed -or !$savedHost.light){throw 'Theme or sidebar choice was not saved'}
    Invoke-Control $sharing CreateInvitation
    $null=Find-Control $sharing OutgoingInvitation
    Invoke-Control $sharing CancelInvitation
    $null=Wait-For { $b=Control $sharing Status;if($b -and $b.Current.Name -eq 'Session ended.'){$b} } 'canceled invitation'
    'Forward and reverse sessions, authenticated host approval and first frame in each direction, failure fallback, recent device pinning, themes, sidebar, Advanced and cancellation passed.'
}catch{
    foreach($p in $sharing,$viewing){if($p -and !$p.HasExited){$s=Control $p Status;if($s){Write-Warning $s.Current.Name}}}
    throw
}finally{
    foreach($p in $sharing,$viewing){
        if($null -ne $p){
            if(!$p.HasExited){$null=$p.CloseMainWindow();if(!$p.WaitForExit(4000)){$p.Kill();$p.WaitForExit()}}
            $p.Dispose()
        }
    }
    $base=[IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    if([IO.Path]::GetFullPath($fixture).StartsWith($base,[StringComparison]::OrdinalIgnoreCase) -and
       [IO.Path]::GetFileName($fixture) -match '^loomdesk-gui-[0-9a-f-]{36}$'){
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}

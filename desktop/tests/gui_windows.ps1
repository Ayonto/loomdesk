# Run on an unlocked Windows test desktop after building the portable package.
param([string]$Bundle = (Join-Path $PSScriptRoot '..\..\dist\desktop\LoomDesk-Windows-x64'),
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
    $null=Wait-For { $b=Control $sharing CopyDevice;if($b -and $b.Current.IsEnabled){$b} } 'initialized host GUI'
    Screenshot $sharing 'loomdesk-dark.png'
    Invoke-Control $sharing Theme
    Start-Sleep -Milliseconds 200
    Screenshot $sharing 'loomdesk-light.png'
    Invoke-Control $sharing NavSettings
    $null=Find-Control $sharing Monitor
    Invoke-Control $sharing NavShare
    # Read this fixture's public device code through the Rust bridge so this
    # test never reads or replaces the real user's Windows clipboard.
    $data='{"action":"device"}' | & (Join-Path $Bundle 'loomdesk.exe') --state-dir (Join-Path $fixture 'viewer') gui-worker
    $device=(($data | Where-Object {$_ -like 'LDUI *'}).Substring(5) | ConvertFrom-Json).value
    Set-Value $sharing ViewerDevice $device.code
    $socket=[Net.Sockets.UdpClient]::new(0)
    $port=$socket.Client.LocalEndPoint.Port
    $socket.Close()
    Set-Value $sharing HostAddress "127.0.0.1:$port"
    Invoke-Control $sharing CreateInvitation
    $code=(Find-Control $sharing EncryptedInvitation).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
    if(!$code.StartsWith('LD-I1-')){throw "Missing encrypted invitation"}
    $viewing=Start-Desktop 'viewer'
    $null=Wait-For { $b=Control $viewing CopyDevice;if($b -and $b.Current.IsEnabled){$b} } 'initialized viewer GUI'
    Set-Value $viewing Invitation $code
    Invoke-Control $viewing Join
    $null=Wait-For { $b=Control $viewing Join; if($b -and $b.Current.Name -eq 'Connect'){$b} } 'reviewed host'
    Invoke-Control $viewing Join
    $panel=Wait-For {Native-Window 'LoomDesk | Access request' $sharing.Id} 'host approval'
    Native-Click $panel 101
    $null=Wait-For {Native-Window 'LoomDesk | Remote desktop' $viewing.Id} 'remote display'
    $null=Wait-For { $b=Control $viewing Status; if($b -and $b.Current.Name -like 'Connected to*'){$b} } 'first rendered frame'
    $panel=Wait-For {Native-Window 'LoomDesk | Sharing this monitor' $sharing.Id} 'approved session'
    Native-Click $panel 102
    $null=Wait-For { $b=Control $viewing Status;if($b -and $b.Current.Name -eq 'Session ended.'){$b} } 'session end'
    foreach($profile in 'host','viewer'){
        $saved=Get-Content -Raw -LiteralPath (Join-Path $fixture "$profile\desktop.json")
        if($saved.Contains('LD-I1-') -or ($saved | ConvertFrom-Json).recent.Count -ne 1){throw "Invalid recent history for $profile"}
    }
    Invoke-Control $viewing NavRecentPCs
    $null=Wait-For { $b=Control $viewing Heading;if($b.Current.Name -eq 'Recent PCs'){$b} } 'history'
    $remembered=(Get-Content -Raw -LiteralPath (Join-Path $fixture 'host\desktop.json') | ConvertFrom-Json).recent[0]
    Invoke-Control $sharing NavRecentPCs
    Invoke-Control $sharing ("Invite-"+$remembered.fingerprint)
    $selected=(Find-Control $sharing ViewerDevice).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
    if($selected -ne $device.code){throw "Recent entry did not preselect the original viewer"}
    Invoke-Control $sharing CreateInvitation
    $next=(Find-Control $sharing EncryptedInvitation).GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
    if(!$next.StartsWith('LD-I1-') -or $next -eq $code){throw "Expected a fresh invitation"}
    Invoke-Control $sharing CancelInvitation
    $null=Wait-For { $b=Control $sharing Status;if($b -and $b.Current.Name -eq 'Session ended.'){$b} } 'canceled fresh invitation'
    'Both themes, settings, encrypted pairing, host approval, remote frame, local stop, recent-PC reinvite and cancellation passed.'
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

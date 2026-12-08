using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Markup;

namespace LoomDeskDesktop {
    public sealed class Peer {
        public string name {get;set;}
        public string fingerprint {get;set;}
        public string code {get;set;}
        public string last {get;set;}
    }
    public sealed class Preferences {
        public bool light {get;set;}
        public bool collapsed {get;set;}
        public List<Peer> recent {get;set;}
        public Preferences(){recent=new List<Peer>();}
    }
    public sealed class Display {
        public int index {get;set;} public int x {get;set;} public int y {get;set;}
        public int width {get;set;} public int height {get;set;}
    }

    internal partial class Desktop {
        readonly Window window;
        readonly string stateDir;
        readonly JavaScriptSerializer json=new JavaScriptSerializer();
        readonly Preferences prefs;
        readonly string settingsFile;
        Process session;
        bool closing, busy, stopping, returnInvite, advanced, showReturn, mapPort=true, authenticated;
        Peer local, pendingPeer;
        Display[] displays=new Display[0];
        string activeRole="", invite="", incoming="", returnCode="", pinned="", note="Ready";
        string listenAddress="", routeInfo="";
        int monitor=0, fps=60;
        string codec="auto", clip="off", receiveFolder="";
        string[] sendFiles=new string[0];
        bool mute;

        [STAThread]
        public static int Main(string[] args){
            try {
                string state=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"LoomDesk");
                if(args.Length==2 && args[0]=="--state-dir") state=Path.GetFullPath(args[1]);
                else if(args.Length!=0) throw new ArgumentException("Expected --state-dir followed by a directory.");
                var app=new Application();
                var desktop=new Desktop(state);
                app.Run(desktop.window);
                return 0;
            } catch(Exception err){MessageBox.Show(err.Message,"LoomDesk",MessageBoxButton.OK,MessageBoxImage.Error);return 1;}
        }
        Desktop(string dir){
            stateDir=dir;Directory.CreateDirectory(dir);
            settingsFile=Path.Combine(dir,"desktop.json");
            prefs=new Preferences();
            if(File.Exists(settingsFile)){
                try{prefs=json.Deserialize<Preferences>(File.ReadAllText(settingsFile))??new Preferences();}
                catch(ArgumentException){note="Could not read saved preferences.";}
                catch(InvalidOperationException){note="Could not read saved preferences.";}
            }
            if(prefs.recent==null) prefs.recent=new List<Peer>();
            prefs.recent.RemoveAll(p=>p==null || String.IsNullOrEmpty(p.fingerprint));
            using(var resource=Assembly.GetExecutingAssembly().GetManifestResourceStream("Shell.xaml")){
                window=(Window)XamlReader.Load(resource);
            }
            window.FontFamily=new System.Windows.Media.FontFamily(new Uri(AppDomain.CurrentDomain.BaseDirectory), "./#IBM Plex Mono");

            window.SourceInitialized+=(s,e)=>ApplyTitle();
            window.Closed+=(s,e)=>{closing=true;Cancel();};
            window.Loaded+=async (s,e)=>{
                try {
                    await Worker(new {action="device"},false);
                    if(local==null) throw new IOException("Could not load this PC's device identity.");
                    Render();
                } catch(Exception err){Status(err.Message);}
            };
            InitLayout();ApplyTheme();Render();
        }
        void Save(){
            string temp=settingsFile+"."+Guid.NewGuid().ToString("N")+".tmp";
            try {
                File.WriteAllText(temp,json.Serialize(prefs),new UTF8Encoding(false));
                if(File.Exists(settingsFile)) File.Replace(temp,settingsFile,null);
                else File.Move(temp,settingsFile);
            } catch(IOException err){Status("Could not save preferences. "+err.Message);}
            catch(UnauthorizedAccessException err){Status(err.Message);}
            finally{if(File.Exists(temp)) File.Delete(temp);}
        }
        void Remember(Peer peer){
            if(peer==null)return;
            peer.last=DateTime.UtcNow.ToString("o");
            prefs.recent.RemoveAll(p=>p.fingerprint==peer.fingerprint);
            prefs.recent.Insert(0,peer);
            if(prefs.recent.Count>20)prefs.recent.RemoveRange(20,prefs.recent.Count-20);
            Save();
        }
        void Approved(Peer peer, string message){
            Remember(peer);
            authenticated=true;incoming="";
            // The worker owns the selections for this session. A later peer
            // should only receive files explicitly chosen for that session.
            sendFiles=new string[0];
            receiveFolder="";
            Status(message);
            Render();
        }
        static string[] Addresses(){
            var routes=new List<string>();
            foreach(var nic in System.Net.NetworkInformation.NetworkInterface.GetAllNetworkInterfaces()){
                if(nic.OperationalStatus!=System.Net.NetworkInformation.OperationalStatus.Up ||
                   nic.NetworkInterfaceType==System.Net.NetworkInformation.NetworkInterfaceType.Loopback)continue;
                foreach(var item in nic.GetIPProperties().UnicastAddresses){
                    var ip=item.Address;
                    if(System.Net.IPAddress.IsLoopback(ip)||ip.IsIPv6LinkLocal||ip.IsIPv6Multicast)continue;
                    if(ip.AddressFamily==System.Net.Sockets.AddressFamily.InterNetworkV6)
                        ip=new System.Net.IPAddress(ip.GetAddressBytes());
                    var value=ip.ToString();if(!routes.Contains(value))routes.Add(value);
                }
            }
            return routes.ToArray();
        }
        void Cancel(){
            stopping=true;
            if(session!=null){try{session.StandardInput.Close();}catch(InvalidOperationException){}catch(IOException){}}
            if(!closing)Status("Ending session…");
        }
        void Handle(string line){
            if(closing)return;
            if(line.StartsWith("LDUI ",StringComparison.Ordinal)){
                var msg=json.Deserialize<Dictionary<string,object>>(line.Substring(5));
                var v=(Dictionary<string,object>)msg["value"];
                switch((string)msg["event"]){
                case "device":
                    local=json.ConvertToType<Peer>(v);
                    if(v.ContainsKey("displays"))displays=json.ConvertToType<Display[]>(v["displays"]);
                    if(displays.Length>0)monitor=displays[0].index;
                    break;
                case "progress": Status((string)v["text"]);Render();break;
                case "authenticated":
                    pendingPeer=json.ConvertToType<Peer>(v);invite="";authenticated=true;
                    Status(activeRole=="share"?"Review the access request on this PC.":"Waiting for host approval…");Render();break;
                case "ready":
                    bool changed=invite!="" && invite!=(string)v["code"];
                    invite=(string)v["code"];returnInvite=(bool)v["reverse"];
                    routeInfo=(string)v["routes"];
                    Status(changed?"Network address changed. Copy the updated invitation.":returnInvite?"Send the return invitation to the host.":"Invitation ready to send.");Render();break;
                case "approved": Approved(json.ConvertToType<Peer>(v),"Approved. Opening the remote desktop…");break;
                }
            } else if(line.StartsWith("Host approved screen sharing")){
                invite="";Approved(pendingPeer,"Sharing this PC. Use End session to stop.");
            } else if(line.StartsWith("First remote frame"))Status("Connected to the remote desktop.");
            else if(line.StartsWith("Connection interrupted"))Status("Connection interrupted. Reconnecting…");
            else if(line.StartsWith("Approved session resumed"))Status("Connection restored.");
            else if(line.StartsWith("Incoming file")||line.StartsWith("Outgoing file")||line.StartsWith("Resuming outgoing file"))Status(line);
            else if(line.StartsWith("Request declined"))Status("Access request declined.");
        }
        async Task Worker(object request,bool live){
            var exe=Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"loomdesk.exe");
            // stateDir is a full Windows directory. A trailing slash immediately
            // before a closing quote must be escaped in the Windows argv syntax.
            string dir=stateDir.TrimEnd('\\')+new string('\\',2*(stateDir.Length-stateDir.TrimEnd('\\').Length));
            var info=new ProcessStartInfo(exe,"--state-dir \""+dir+"\" gui-worker"){
                UseShellExecute=false, CreateNoWindow=true, RedirectStandardInput=true,RedirectStandardOutput=true,RedirectStandardError=true,
                StandardOutputEncoding=Encoding.UTF8,StandardErrorEncoding=Encoding.UTF8
            };
            info.EnvironmentVariables["LOOMDESK_DESKTOP_PID"]=Process.GetCurrentProcess().Id.ToString();
            using(var p=new Process{StartInfo=info}){
                p.Start();
                if(live)session=p;
                var errors=ReadErrors(p);
                try {
                    byte[] data=Encoding.UTF8.GetBytes(json.Serialize(request)+"\n");
                    await p.StandardInput.BaseStream.WriteAsync(data,0,data.Length);
                    await p.StandardInput.BaseStream.FlushAsync();
                    if(!live)p.StandardInput.Close();
                    string line;
                    while((line=await p.StandardOutput.ReadLineAsync())!=null)Handle(line);
                    string error=await errors;
                    await Task.Run(()=>p.WaitForExit());
                    if(p.ExitCode!=0 && !stopping)throw new IOException(String.IsNullOrWhiteSpace(error)?"The session stopped unexpectedly.":error);
                }finally{
                    if(live)session=null;
                    // EOF also cancels the Rust session on exceptions and launcher exit.
                    try{p.StandardInput.Close();}catch(InvalidOperationException){}catch(IOException){}
                }
            }
        }
        async Task<string> ReadErrors(Process p){
            string last="", failure="", line;
            while((line=await p.StandardError.ReadLineAsync())!=null){
                if(line.StartsWith("Error: "))failure=line.Substring(7);
                if(!String.IsNullOrWhiteSpace(line))last=line.Trim();
                if(line.StartsWith("System audio unavailable") || line.StartsWith("File sending stopped") ||
                    line.StartsWith("File receiving stopped") || line.StartsWith("Clipboard sync stopped")) Status(line);
            }
            return failure!=""?failure:last;
        }
        async void ConnectBack(){
            if(session==null || activeRole!="share" || authenticated)return;
            string code=returnCode.Trim();
            if(!code.StartsWith("LDR2-",StringComparison.Ordinal) || code.Length>650){Status("Paste the viewer’s return invitation.");return;}
            try{
                var data=Encoding.UTF8.GetBytes(code+"\n");
                await session.StandardInput.BaseStream.WriteAsync(data,0,data.Length);
                await session.StandardInput.BaseStream.FlushAsync();
                Status("Trying the viewer’s addresses…");Render();
            }catch(Exception err){Status(err.Message);}
        }
        async void Start(bool host){
            if(busy || local==null)return;
            string code=incoming.Trim();
            if(!host && code.Length==0){Status("Paste the invitation from the person sharing their screen.");return;}
            busy=true;stopping=false;invite="";pendingPeer=null;showReturn=false;authenticated=false;returnInvite=false;returnCode="";
            activeRole=host?"share":"connect";
            Status(host?"Finding addresses for the invitation…":"Trying the host’s addresses…");Render();
            try {
                string action=host?"offer":code.StartsWith("LD-I1-",StringComparison.Ordinal)?"join":"dial";
                var recipient=prefs.recent.Find(p=>p.fingerprint==pinned);
                await Worker(new {action=action,code=host?(recipient==null?"":recipient.code??""):code,address=listenAddress.Trim(),routes=Addresses(),map_port=mapPort,expected=pinned,
                    monitor=monitor,fps=fps,encoder=codec,clipboard=clip,light=prefs.light,mute=mute,files=sendFiles,
                    folder=receiveFolder.Length==0?null:receiveFolder},true);
                if(note!="Access request declined.")Status("Session ended.");
            }catch(Exception err){if(!closing)Status(err.Message);}
            finally{busy=false;activeRole="";invite="";returnCode="";stopping=false;returnInvite=false;authenticated=false;if(!closing)Render();}
        }
    }
}

using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shapes;
using Microsoft.Win32;
using Forms=System.Windows.Forms;

namespace LoomDeskDesktop {
    internal partial class Desktop {
        string page="Connect";
        readonly Dictionary<string,Button> nav=new Dictionary<string,Button>();
        T Find<T>(string name) where T:FrameworkElement {return (T)window.FindName(name);}
        static void Bind(FrameworkElement el,DependencyProperty property,string brush){el.SetResourceReference(property,brush);}
        static void Id(FrameworkElement el,string name){AutomationProperties.SetAutomationId(el,name);}
        static TextBlock Text(string value,double size=13,string color="Ink",bool bold=false){
            var t=new TextBlock{Text=value??"",FontSize=size,FontWeight=bold?FontWeights.Bold:FontWeights.Normal};
            Bind(t,TextBlock.ForegroundProperty,color);return t;
        }
        static Button ActionButton(string title,Action action,bool primary=false){
            var b=new Button{Content=title,FontWeight=primary?FontWeights.Bold:FontWeights.Normal};
            if(primary){Bind(b,Button.BackgroundProperty,"Accent");Bind(b,Button.ForegroundProperty,"AccentInk");Bind(b,Button.BorderBrushProperty,"Accent");}
            b.Click+=(s,e)=>action();return b;
        }
        static Border Box(UIElement child,int pad=18){
            var border=new Border{BorderThickness=new Thickness(1),CornerRadius=new CornerRadius(4),Padding=new Thickness(pad),Child=child};
            Bind(border,Border.BackgroundProperty,"Panel");Bind(border,Border.BorderBrushProperty,"Line");return border;
        }
        static void Gap(Panel p,int n){p.Children.Add(new Border{Height=n});}
        static Grid Pair(UIElement left,UIElement right,bool equal=false){
            var g=new Grid();g.ColumnDefinitions.Add(new ColumnDefinition());g.ColumnDefinitions.Add(new ColumnDefinition{Width=new GridLength(14)});
            g.ColumnDefinitions.Add(new ColumnDefinition{Width=equal?new GridLength(1,GridUnitType.Star):GridLength.Auto});
            g.Children.Add(left);Grid.SetColumn(right,2);g.Children.Add(right);return g;
        }
        static StackPanel Section(string heading){
            var p=new StackPanel();var title=new DockPanel();
            var t=Text(heading,15,"Ink",true);t.VerticalAlignment=VerticalAlignment.Center;DockPanel.SetDock(t,Dock.Left);title.Children.Add(t);
            var rule=new Border{Height=1,Margin=new Thickness(13,0,0,0),VerticalAlignment=VerticalAlignment.Center};
            Bind(rule,Border.BackgroundProperty,"Line");title.Children.Add(rule);p.Children.Add(title);Gap(p,15);return p;
        }
        static TextBox Field(string value,string id,Action<string> changed,bool code=false){
            var input=new TextBox{Text=value??"",MaxLength=code?24000:260};
            if(code){input.TextWrapping=TextWrapping.Wrap;input.Height=58;input.VerticalContentAlignment=VerticalAlignment.Top;input.VerticalScrollBarVisibility=ScrollBarVisibility.Auto;}
            Id(input,id);AutomationProperties.SetName(input,id);
            input.TextChanged+=(s,e)=>changed(input.Text);return input;
        }
        void Status(string text){
            note=text;
            if(closing)return;
            var t=Find<TextBlock>("Status");t.Text=text;t.ToolTip=text;
        }
        void Copy(string text,string description){
            try{if(!String.IsNullOrEmpty(text)){Clipboard.SetText(text);Status(description+" copied.");}}
            catch(ExternalException){Status("Clipboard is busy. Try Copy again.");}
        }
        void Paste(TextBox field){
            try{if(Clipboard.ContainsText())field.Text=Clipboard.GetText().Trim();else Status("Copy a LoomDesk code first.");}
            catch(ExternalException){Status("Clipboard is busy. Try Paste again.");}
        }
        [DllImport("dwmapi.dll")]static extern int DwmSetWindowAttribute(IntPtr hwnd,int key,ref int value,int size);
        void ApplyTitle(){var h=new WindowInteropHelper(window).Handle;if(h!=IntPtr.Zero){int dark=prefs.light?0:1;DwmSetWindowAttribute(h,20,ref dark,4);}}
        void ApplyTheme(){
            var keys=new[]{"Base","Rail","Panel","Field","Ink","Muted","Line","Accent","AccentInk","Active"};
            var palette=prefs.light?new[]{"#F4F4F2","#F9F9F7","#FFFFFF","#F6F6F4","#202124","#555759","#CBCBCD","#AE302A","#FFFFFF","#F9E5E2"}:
                new[]{"#111213","#171819","#1B1C1E","#121314","#F5F2EE","#ABA8A5","#393A3C","#FF685D","#1F100F","#342222"};
            for(int i=0;i<keys.Length;i++)window.Resources[keys[i]]=new SolidColorBrush((Color)ColorConverter.ConvertFromString(palette[i]));
            Find<Button>("Theme").Content=prefs.light?"Dark mode":"Light mode";ApplyTitle();
        }
        void InitLayout(){
            var theme=Find<Button>("Theme");Id(theme,"Theme");theme.Click+=(s,e)=>{prefs.light=!prefs.light;ApplyTheme();Save();Render();};
            string[] pages={"Connect","Share","Recent PCs","Settings"};
            string[] icons={"M2 3 H18 V14 H2 Z M7 18 H13 M10 14 V18","M2 10 V17 H17 V10 M10 13 V2 M5 7 L10 2 15 7",
                "M3 6 A8 8 0 1 1 2 12 M2 2 V7 H7 M10 5 V10 L14 12","M2 5 H18 M2 14 H18 M7 2 V8 M13 11 V17"};
            for(int i=0;i<pages.Length;i++){
                string name=pages[i];var b=ActionButton(name,()=>Go(name));b.HorizontalContentAlignment=HorizontalAlignment.Left;
                b.Padding=new Thickness(12,11,8,11);b.Margin=new Thickness(0,0,0,5);Id(b,"Nav"+name.Replace(" ",""));
                var row=new StackPanel{Orientation=Orientation.Horizontal};var mark=new System.Windows.Shapes.Path{
                    Width=18,Height=18,Data=Geometry.Parse(icons[i]),Stretch=Stretch.Uniform,StrokeThickness=1.4,Margin=new Thickness(0,0,13,0)};
                mark.SetBinding(Shape.StrokeProperty,new System.Windows.Data.Binding("Foreground"){Source=b});
                row.Children.Add(mark);row.Children.Add(new TextBlock{Text=name});b.Content=row;
                nav[name]=b;Find<StackPanel>("Nav").Children.Add(b);
            }
        }
        void Go(string where){page=where;Render();}
        static string Short(Peer peer){
            if(peer==null || peer.fingerprint.Length<12)return "Loading…";
            string f=peer.fingerprint.ToUpperInvariant();return f.Substring(0,4)+" "+f.Substring(4,4)+" "+f.Substring(8,4);
        }
        void Render(){
            foreach(var item in nav){
                bool active=item.Key==page;
                Bind(item.Value,Button.BackgroundProperty,active?"Active":"Rail");Bind(item.Value,Button.ForegroundProperty,active?"Accent":"Muted");
                Bind(item.Value,Button.BorderBrushProperty,active?"Line":"Rail");item.Value.FontWeight=active?FontWeights.Bold:FontWeights.Normal;
            }
            Find<TextBlock>("LocalName").Text=local==null?Environment.MachineName:local.name;
            string title,lead;FrameworkElement content;
            switch(page){
                case "Share":title="Share this PC";lead="Invite one viewer to your Windows desktop.";content=Share();break;
                case "Recent PCs":title="Recent PCs";lead="Devices that completed an approved connection with this PC.";content=History(false);break;
                case "Settings":title="Session settings";lead="Choose what to use for the next connection.";content=Settings();break;
                default:title="Remote desktop";lead="Connect to another PC using its invitation.";content=Connect();break;
            }
            Find<TextBlock>("Heading").Text=title;Find<TextBlock>("Lead").Text=lead;Find<ContentControl>("Body").Content=content;Status(note);
        }
        Border IdentityCard(){
            var p=Section("This device");
            p.Children.Add(Text(local==null?Environment.MachineName:local.name,19,"Ink",true));
            var fp=Text(Short(local),16,"Accent");fp.Margin=new Thickness(0,3,0,9);p.Children.Add(fp);
            fp.ToolTip=local==null?"":local.fingerprint;
            p.Children.Add(Text("Give your device code to the person sharing their screen.",12,"Muted"));Gap(p,14);
            var copy=ActionButton("Copy device code",()=>Copy(local.code,"Device code"));copy.IsEnabled=local!=null;Id(copy,"CopyDevice");
            copy.HorizontalAlignment=HorizontalAlignment.Left;p.Children.Add(copy);return Box(p);
        }
        TextBox CodeRow(StackPanel p,string label,string value,string id,Action<string> setter){
            var input=Field(value,id,setter,true);
            var paste=ActionButton("Paste",()=>Paste(input));paste.Padding=new Thickness(9,3,9,3);paste.FontSize=11;
            var l=Text(label,12,"Muted");l.VerticalAlignment=VerticalAlignment.Center;
            p.Children.Add(Pair(l,paste));Gap(p,6);p.Children.Add(input);return input;
        }
        FrameworkElement Connect(){
            var all=new StackPanel();
            var p=Section("Connect to a PC");
            if(pinned!=""){var selected=prefs.recent.FirstOrDefault(x=>x.fingerprint==pinned);
                p.Children.Add(Text("Selected: "+(selected==null?pinned:selected.name),12,"Accent"));
                p.Children.Add(ActionButton("Clear selection",()=>{pinned="";reviewed=null;Render();}));Gap(p,7);}
            Button join=null; TextBlock identity=null;
            CodeRow(p,"Host invitation",incoming,"Invitation",v=>{
                incoming=v;reviewed=null;if(join!=null)join.Content="Review invitation";if(identity!=null){identity.Text="";identity.Visibility=Visibility.Collapsed;}
            });
            identity=Text(reviewed==null?"":reviewed.name+"\n"+reviewed.fingerprint,12,"Muted");identity.Margin=new Thickness(0,9,0,0);
            identity.Visibility=reviewed==null?Visibility.Collapsed:Visibility.Visible;p.Children.Add(identity);
            Gap(p,14);join=ActionButton(reviewed==null?"Review invitation":"Connect",()=>Start(false),true);Id(join,"Join");
            join.IsEnabled=!busy&&local!=null;join.HorizontalAlignment=HorizontalAlignment.Left;p.Children.Add(join);
            all.Children.Add(Pair(IdentityCard(),Box(p),true));Gap(all,18);
            if(busy){all.Children.Add(SessionBox());Gap(all,18);}
            all.Children.Add(History(true));
            if(displays.Length>0){Gap(all,18);all.Children.Add(DisplayMap());}
            return all;
        }
        Border DisplayMap(){
            var p=Section("Local displays");
            var map=new Canvas{Height=113,ClipToBounds=true};Id(map,"DisplayMap");
            // Reading panels are solid. Only this spatial inspector has a dot grid.
            var dot=new GeometryDrawing();
            dot.Geometry=new EllipseGeometry(new Point(1,1),0.85,0.85);
            var gridBrush=new DrawingBrush(dot){TileMode=TileMode.Tile,Stretch=Stretch.None,AlignmentX=AlignmentX.Left,AlignmentY=AlignmentY.Top,
                ViewboxUnits=BrushMappingMode.Absolute,Viewbox=new Rect(0,0,12,12),ViewportUnits=BrushMappingMode.Absolute,Viewport=new Rect(0,0,12,12)};
            var field=new Border{Child=map,Padding=new Thickness(4),BorderThickness=new Thickness(1),CornerRadius=new CornerRadius(3)};
            Bind(field,Border.BackgroundProperty,"Field");Bind(field,Border.BorderBrushProperty,"Line");p.Children.Add(field);
            Action draw=()=>{
                if(map.ActualWidth<1)return;
                dot.Brush=(Brush)window.FindResource("Line");map.Background=gridBrush;
                map.Children.Clear();
                int left=displays.Min(d=>d.x),top=displays.Min(d=>d.y);
                int width=displays.Max(d=>d.x+d.width)-left,height=displays.Max(d=>d.y+d.height)-top;
                double scale=Math.Min((map.ActualWidth-30)/Math.Max(1,width),85.0/Math.Max(1,height));
                foreach(var display in displays){
                    var b=ActionButton("Monitor "+display.index,()=>{monitor=display.index;Status("Host capture set to monitor "+monitor+".");Render();});
                    b.Width=Math.Max(1,display.width*scale-2);b.Height=Math.Max(1,display.height*scale-2);b.Padding=new Thickness(0);
                    var legend=new StackPanel();legend.Children.Add(Text("Monitor "+display.index,12,monitor==display.index?"Accent":"Ink",true));
                    if(b.Width>90 && b.Height>42)legend.Children.Add(Text(display.width+" × "+display.height,10,"Muted"));
                    b.Content=legend;b.ToolTip="Use monitor "+display.index+" for sharing";Id(b,"Display"+display.index);
                    if(display.index==monitor){Bind(b,Button.BorderBrushProperty,"Accent");Bind(b,Button.BackgroundProperty,"Active");}
                    Canvas.SetLeft(b,(map.ActualWidth-width*scale)/2+(display.x-left)*scale);
                    Canvas.SetTop(b,(map.Height-height*scale)/2+(display.y-top)*scale);map.Children.Add(b);
                }
            };
            map.SizeChanged+=(s,e)=>draw();return Box(p);
        }
        Border SessionBox(){
            var p=Section(activeRole=="share"?"Host session":"Viewer session");
            var status=Text(note,13,"Muted");status.VerticalAlignment=VerticalAlignment.Center;
            p.Children.Add(Pair(status,ActionButton("End session",Cancel)));return Box(p);
        }
        FrameworkElement Share(){
            var all=new StackPanel();var p=Section("Viewer access");
            CodeRow(p,"Viewer device code",deviceInput,"ViewerDevice",v=>deviceInput=v);
            Gap(p,13);p.Children.Add(Text("Address the viewer can reach",12,"Muted"));Gap(p,5);
            p.Children.Add(Field(listenAddress,"HostAddress",v=>listenAddress=v));
            Gap(p,6);p.Children.Add(Text("The LAN address is filled in. For internet access, enter your reachable IP and UDP port.",12,"Muted"));
            Gap(p,14);var create=ActionButton("Create invitation",()=>Start(true),true);
            Id(create,"CreateInvitation");create.IsEnabled=!busy&&local!=null;create.HorizontalAlignment=HorizontalAlignment.Left;p.Children.Add(create);
            all.Children.Add(Box(p));Gap(all,16);
            if(invite!=""){
                var ready=Section("Invitation ready");
                ready.Children.Add(Text("Send this invitation to "+pendingPeer.name+". It expires in five minutes. You will approve the request on this PC.",13,"Muted"));Gap(ready,10);
                var sealedCode=Field(invite,"EncryptedInvitation",v=>{},true);sealedCode.IsReadOnly=true;
                ready.Children.Add(sealedCode);Gap(ready,10);
                var copy=ActionButton("Copy invitation",()=>Copy(invite,"Invitation"),true);Id(copy,"CopyInvitation");
                var cancel=ActionButton("Cancel invitation",Cancel);Id(cancel,"CancelInvitation");
                ready.Children.Add(Pair(copy,cancel));all.Children.Add(Box(ready));
            }else if(busy)all.Children.Add(SessionBox());
            return all;
        }
        Border History(bool compact){
            var p=Section("Recent connections");
            if(prefs.recent.Count==0){
                p.Children.Add(Text("No recent PCs",14,"Ink",true));Gap(p,5);
                p.Children.Add(Text("Your first approved connection will appear here.",12,"Muted"));
            }else{
                foreach(var peer in prefs.recent.Take(compact?3:20)){
                    var details=new StackPanel();details.Children.Add(Text(peer.name,14,"Ink",true));
                    DateTime dt;string date=DateTime.TryParse(peer.last,out dt)?dt.ToLocalTime().ToString("yyyy-MM-dd HH:mm"):"";
                    details.Children.Add(Text(Short(peer)+"  /  "+date,11,"Muted"));
                    var actions=new WrapPanel();var share=ActionButton("Invite",()=>{deviceInput=peer.code;Go("Share");});
                    var join=ActionButton("Connect",()=>{pinned=peer.fingerprint;reviewed=null;incoming="";Go("Connect");});
                    Id(share,"Invite-"+peer.fingerprint);Id(join,"Connect-"+peer.fingerprint);
                    foreach(var b in new[]{share,join}){b.Padding=new Thickness(8,5,8,5);b.Margin=new Thickness(3,0,0,0);actions.Children.Add(b);}
                    if(!compact){var forget=ActionButton("Forget",()=>{prefs.recent.Remove(peer);if(pinned==peer.fingerprint)pinned="";Save();Render();});forget.Margin=new Thickness(3,0,0,0);forget.Padding=new Thickness(8,5,8,5);actions.Children.Add(forget);}
                    var row=Pair(details,actions);row.Margin=new Thickness(0,3,0,8);p.Children.Add(row);
                }
                if(compact&&prefs.recent.Count>3)p.Children.Add(ActionButton("View all recent PCs",()=>Go("Recent PCs")));
            }
            return Box(p);
        }
        static void Choices(StackPanel section,string label,string[] values,string selected,Action<string> change){
            section.Children.Add(Text(label,12,"Muted"));Gap(section,5);var row=new WrapPanel();
            foreach(string choice in values){
                var b=ActionButton(choice,()=>change(choice));b.Padding=new Thickness(10,5,10,5);b.Margin=new Thickness(0,0,5,4);
                if(selected==choice){Bind(b,Button.BorderBrushProperty,"Accent");Bind(b,Button.ForegroundProperty,"Accent");}
                row.Children.Add(b);
            }
            section.Children.Add(row);Gap(section,9);
        }
        FrameworkElement Settings(){
            var all=new StackPanel();var media=Section("Screen & audio");
            Choices(media,"Host video encoder",new[]{"auto","nvenc","vp8"},codec,v=>{codec=v;Render();});
            Choices(media,"Maximum frames per second",new[]{"15","30","60","120"},fps.ToString(),v=>{fps=int.Parse(v);Render();});
            media.Children.Add(Text("Host monitor index",12,"Muted"));Gap(media,5);
            var mon=Field(monitor.ToString(),"Monitor",v=>{int n;if(int.TryParse(v,out n)&&n>=0)monitor=n;});
            mon.Width=90;mon.HorizontalAlignment=HorizontalAlignment.Left;media.Children.Add(mon);Gap(media,7);
            var sound=new CheckBox{Content="Mute viewer playback",IsChecked=mute};sound.Click+=(s,e)=>mute=sound.IsChecked==true;media.Children.Add(sound);
            var data=Section("Clipboard & files");
            Choices(data,"Viewer clipboard access",new[]{"off","send","receive","both"},clip,v=>{clip=v;Render();});
            data.Children.Add(Text("Files to offer",12,"Muted"));Gap(data,5);
            var files=ActionButton(sendFiles.Length==0?"Choose files…":sendFiles.Length+" selected · Change",()=>{
                var dlg=new OpenFileDialog{Multiselect=true,Title="Files to offer to the peer"};
                if(dlg.ShowDialog(window)==true){sendFiles=dlg.FileNames;Render();}
            });data.Children.Add(files);
            if(sendFiles.Length>0)data.Children.Add(ActionButton("Clear files",()=>{sendFiles=new string[0];Render();}));
            Gap(data,10);data.Children.Add(Text("Receive folder",12,"Muted"));Gap(data,5);
            data.Children.Add(ActionButton(receiveFolder==""?"Choose folder…":"Change folder…",()=>{
                using(var dlg=new Forms.FolderBrowserDialog{Description="Choose where received files will be saved"}){if(dlg.ShowDialog()==Forms.DialogResult.OK){receiveFolder=dlg.SelectedPath;Render();}}
            }));
            if(receiveFolder!=""){data.Children.Add(Text(receiveFolder,11,"Muted"));data.Children.Add(ActionButton("Disable receiving",()=>{receiveFolder="";Render();}));}
            all.Children.Add(Pair(Box(media),Box(data),true));Gap(all,16);
            var preview=Section("Local preview");preview.Children.Add(Text("Inspect the selected monitor and encoder before sharing.",12,"Muted"));Gap(preview,10);
            preview.Children.Add(ActionButton("Open preview",()=>{
                try{System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(System.IO.Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"loomdesk.exe"),
                    "preview --monitor "+monitor+" --fps "+fps+" --encoder "+codec){UseShellExecute=false,CreateNoWindow=true});}
                catch(Exception e){Status(e.Message);}
            }));all.Children.Add(Box(preview));return all;
        }
    }
}

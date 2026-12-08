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
            var sidebar=Find<Button>("Sidebar");sidebar.Click+=(s,e)=>{prefs.collapsed=!prefs.collapsed;Save();Render();};
            string[] pages={"Connect","Recent PCs","Settings"};
            string[] icons={"M2 3 H18 V14 H2 Z M7 18 H13 M10 14 V18",
                "M3 6 A8 8 0 1 1 2 12 M2 2 V7 H7 M10 5 V10 L14 12","M2 5 H18 M2 14 H18 M7 2 V8 M13 11 V17"};
            for(int i=0;i<pages.Length;i++){
                string name=pages[i];var b=ActionButton(name,()=>Go(name));b.HorizontalContentAlignment=HorizontalAlignment.Left;
                b.Padding=new Thickness(12,11,8,11);b.Margin=new Thickness(0,0,0,5);Id(b,"Nav"+name.Replace(" ",""));
                var row=new StackPanel{Orientation=Orientation.Horizontal};var mark=new System.Windows.Shapes.Path{
                    Width=18,Height=18,Data=Geometry.Parse(icons[i]),Stretch=Stretch.Uniform,StrokeThickness=1.4,Margin=new Thickness(0,0,13,0)};
                mark.SetBinding(Shape.StrokeProperty,new System.Windows.Data.Binding("Foreground"){Source=b});
                row.Children.Add(mark);row.Children.Add(new TextBlock{Text=name=="Connect"?"Connections":name});b.ToolTip=name=="Connect"?"Connections":name;AutomationProperties.SetName(b,(string)b.ToolTip);b.Content=row;
                nav[name]=b;Find<StackPanel>("Nav").Children.Add(b);
            }
        }
        void Go(string where){page=where;Render();Find<ScrollViewer>("PageScroll").ScrollToTop();}
        static string Short(Peer peer){
            if(peer==null || peer.fingerprint.Length<12)return "Loading…";
            string f=peer.fingerprint.ToUpperInvariant();return f.Substring(0,4)+" "+f.Substring(4,4)+" "+f.Substring(8,4);
        }
        void Render(){
            ((Grid)window.Content).ColumnDefinitions[0].Width=new GridLength(prefs.collapsed?66:190);
            Find<StackPanel>("LocalInfo").Visibility=prefs.collapsed?Visibility.Collapsed:Visibility.Visible;
            var sidebar=Find<Button>("Sidebar");sidebar.ToolTip=prefs.collapsed?"Expand sidebar":"Collapse sidebar";AutomationProperties.SetName(sidebar,(string)sidebar.ToolTip);
            foreach(var item in nav){
                var row=(StackPanel)item.Value.Content;
                row.Children[1].Visibility=prefs.collapsed?Visibility.Collapsed:Visibility.Visible;
                ((FrameworkElement)row.Children[0]).Margin=new Thickness(0,0,prefs.collapsed?0:13,0);
                bool active=item.Key==page;
                Bind(item.Value,Button.BackgroundProperty,active?"Active":"Rail");Bind(item.Value,Button.ForegroundProperty,active?"Accent":"Muted");
                Bind(item.Value,Button.BorderBrushProperty,active?"Line":"Rail");item.Value.FontWeight=active?FontWeights.Bold:FontWeights.Normal;
            }
            Find<TextBlock>("LocalName").Text=local==null?Environment.MachineName:local.name;
            string title,lead;FrameworkElement content;
            switch(page){
                case "Recent PCs":title="Recent PCs";lead="Devices that completed an approved connection with this PC.";content=History(false);break;
                case "Settings":title="Session settings";lead="Choose what to use for the next connection.";content=Settings();break;
                default:title="Remote access";lead=busy?(activeRole=="share"?"Sharing requires your approval on this PC.":"The person sharing must approve your request."):"Start on the PC whose screen you want to share.";content=Connect();break;
            }
            Find<TextBlock>("Heading").Text=title;Find<TextBlock>("Lead").Text=lead;Find<ContentControl>("Body").Content=content;Status(note);
        }
        TextBox CodeRow(StackPanel p,string label,string value,string id,Action<string> setter){
            var input=Field(value,id,setter,true);
            var paste=ActionButton("Paste",()=>Paste(input));paste.Padding=new Thickness(9,3,9,3);paste.FontSize=11;
            var l=Text(label,12,"Muted");l.VerticalAlignment=VerticalAlignment.Center;
            p.Children.Add(Pair(l,paste));Gap(p,6);p.Children.Add(input);return input;
        }
        Button StepButton(string label,string id,Action action,bool primary){
            var b=ActionButton(label,action,primary);Id(b,id);b.HorizontalAlignment=HorizontalAlignment.Left;b.IsEnabled=local!=null;return b;
        }
        FrameworkElement Connect(){
            var all=new StackPanel();
            if(pinned!=""){
                var peer=prefs.recent.FirstOrDefault(x=>x.fingerprint==pinned);
                var selected=Text("Selected PC · "+(peer==null?pinned:peer.name),13,"Muted");
                all.Children.Add(Pair(selected,ActionButton("Clear selection",()=>{pinned="";Render();})));Gap(all,14);
            }
            if(busy){
                var panel=Section(activeRole=="share"?"Share this PC":"View another PC");
                if(invite!=""){
                    panel.Children.Add(Text(returnInvite?"Send this return invitation to the host":"Send this invitation to your viewer",19,"Ink",true));Gap(panel,6);
                    panel.Children.Add(Text(returnInvite?"On the sharing PC, open Connect back and paste it there.":"The viewer pastes it into View another PC. You’ll approve their request here.",13,"Muted"));Gap(panel,14);
                    var field=Field(invite,"OutgoingInvitation",v=>{},true);field.IsReadOnly=true;panel.Children.Add(field);Gap(panel,10);
                    panel.Children.Add(Pair(StepButton(returnInvite?"Copy return invitation":"Copy invitation","CopyInvitation",()=>Copy(invite,"Invitation"),true),
                        StepButton("Cancel invitation","CancelInvitation",Cancel,false)));
                    Gap(panel,12);panel.Children.Add(Text(routeInfo+" · Expires in five minutes",12,"Muted"));
                }else{
                    panel.Children.Add(Text(note,15));Gap(panel,12);panel.Children.Add(StepButton(authenticated?"End session":"Cancel","Stop",Cancel,false));
                }
                all.Children.Add(Box(panel));Gap(all,14);
                if(activeRole=="share" && !authenticated){
                    var back=Section("Viewer can’t reach this PC?");
                    back.Children.Add(StepButton(showReturn?"Hide return invitation":"Connect back","ShowReturn",()=>{showReturn=!showReturn;Render();},false));
                    if(showReturn){Gap(back,10);CodeRow(back,"Return invitation from the viewer",returnCode,"ReturnCode",v=>returnCode=v);Gap(back,10);
                        back.Children.Add(StepButton("Connect to viewer","ConnectBack",ConnectBack,true));}
                    all.Children.Add(Box(back));
                }
                return all;
            }
            var host=Section("Share this PC");
            host.Children.Add(Text(local==null?Environment.MachineName:local.name,20,"Ink",true));Gap(host,7);
            host.Children.Add(Text("Send one invitation to the person who will view your screen. You choose whether to allow control.",13,"Muted"));Gap(host,19);
            host.Children.Add(StepButton("Create invitation","CreateInvitation",()=>Start(true),true));
            var join=Section("View another PC");
            CodeRow(join,"Invitation from the host",incoming,"Invitation",v=>incoming=v);Gap(join,12);
            join.Children.Add(StepButton("Connect","Join",()=>Start(false),true));
            all.Children.Add(Pair(Box(host),Box(join),true));Gap(all,16);
            var advancedBox=Section("Network");
            var toggle=StepButton(advanced?"Hide advanced options":"Advanced","Advanced",()=>{advanced=!advanced;Render();},false);
            if(!advanced){
                string network=String.IsNullOrWhiteSpace(listenAddress)?"Automatic direct connection":"Manual address · "+listenAddress;
                advancedBox.Children.Add(Pair(Text(network,13,"Muted"),toggle));
            }
            else{
                advancedBox.Children.Add(Pair(Text("Connection options",13,"Muted"),toggle));Gap(advancedBox,12);
                advancedBox.Children.Add(Text("Manual listening address (optional)",12,"Muted"));Gap(advancedBox,5);
                advancedBox.Children.Add(Field(listenAddress,"HostAddress",v=>listenAddress=v));Gap(advancedBox,5);
                advancedBox.Children.Add(Text("Leave blank for automatic discovery. For an existing forward, enter IP:port or [IPv6]:port.",12,"Muted"));Gap(advancedBox,10);
                var mapper=new CheckBox{Content="Request a temporary UDP port on my router",IsChecked=mapPort};Id(mapper,"MapPort");
                mapper.Click+=(s,e)=>mapPort=mapper.IsChecked==true;advancedBox.Children.Add(mapper);
            }
            all.Children.Add(Box(advancedBox));Gap(all,16);
            if(prefs.recent.Count>0){all.Children.Add(History(true));Gap(all,16);}
            if(displays.Length>0)all.Children.Add(DisplayMap());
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
        Border History(bool compact){
            var p=Section("Recent connections");
            if(prefs.recent.Count==0){
                p.Children.Add(Text("No recent PCs",14,"Ink",true));Gap(p,5);
                p.Children.Add(Text("Your first approved connection will appear here.",12,"Muted"));
            }else{
                foreach(var peer in prefs.recent.Take(compact?3:20)){
                    var details=new StackPanel();details.Children.Add(Text(peer.name,14,"Ink",true));
                    DateTime dt;string date=DateTime.TryParse(peer.last,out dt)?dt.ToLocalTime().ToString("yyyy-MM-dd HH:mm"):"";
                    details.Children.Add(Text("Fingerprint "+Short(peer)+"  /  "+date,11,"Muted"));
                    var actions=new WrapPanel();var share=ActionButton("Invite",()=>{if(busy)return;pinned=peer.fingerprint;Go("Connect");Start(true);});
                    var join=ActionButton("Connect",()=>{if(busy)return;pinned=peer.fingerprint;incoming="";Go("Connect");});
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
            var all=new StackPanel();
            if(local!=null){
                var identity=Section("Device identity");identity.Children.Add(Text(local.name,16,"Ink",true));Gap(identity,5);
                var fp=Text("Verification fingerprint · "+local.fingerprint,12,"Muted");identity.Children.Add(fp);
                all.Children.Add(Box(identity));Gap(all,14);
            }
            if(displays.Length>0){all.Children.Add(DisplayMap());Gap(all,14);}
            var media=Section("Screen & audio");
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

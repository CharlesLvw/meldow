// Desktop test of four synthetic video cards. Only counts and fixed status codes leave the process.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace MeldowWindowTrial {
    public sealed class Result {
        public string status = "failed";
        public string stage = "startup";
        public string reason = "not_run";
        public int slot;
        public int viewers;
        public int picture_checks;
        public int dark_samples;
        public int mismatches;
        public int failed_reads;
        public int child_matches;
        public int direct_screen_checks;
        public int direct_screen_matches;
        public int higher_siblings;
        public int exact_black;
        public bool layered;
        public int stage_backdrop;
        public bool content_after_hiding_webview;
        public bool reference_visible;
        public int focus_changes;
        public int picture_clicks;
        public int title_drags;
        public int peer_position_checks;
        public int closed;
        public int survivors;
        public int elapsed_ms;
    }

    public sealed class Probe {
        [StructLayout(LayoutKind.Sequential)]
        struct Point {
            internal int X,Y;
            internal Point(int x, int y) { X=x; Y=y; }
        }
        [StructLayout(LayoutKind.Sequential)]
        struct Rect {
            internal int L,T,R,B;
            internal int W { get { return R-L; } }
            internal int H { get { return B-T; } }
        }
        [StructLayout(LayoutKind.Sequential)]
        struct MouseInput {
            internal int dx,dy;
            internal uint data,flags,time;
            internal UIntPtr extra;
        }
        [StructLayout(LayoutKind.Sequential)]
        struct Input {
            internal uint type;
            internal MouseInput mouse;
        }

        delegate bool EnumProc(IntPtr hwnd, IntPtr state);
        [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc callback, IntPtr data);
        [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent,EnumProc callback, IntPtr data);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h,StringBuilder s,int max);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h,StringBuilder s,int max);
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll")] static extern bool IsWindow(IntPtr h);
        [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h,out uint pid);
        [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h,out Rect rect);
        [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h,ref Point point);
        [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
        [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr hwnd,IntPtr order,int x,int y,int w,int h,uint flags);
        [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint action, uint param, out Rect result, uint flags);
        [DllImport("user32.dll")] static extern bool GetCursorPos(out Point p);
        [DllImport("user32.dll")] static extern bool SetCursorPos(int x,int y);
        [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point p);
        [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h,uint flag);
        [DllImport("user32.dll")] static extern uint SendInput(uint count,Input[] input,int size);
        [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr h,uint msg,IntPtr wp,IntPtr lp,uint options,uint wait,out UIntPtr result);
        [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h,uint cmd);
        [DllImport("user32.dll")] static extern int GetWindowLongW(IntPtr h,int index);
        [DllImport("user32.dll")] static extern bool ShowWindowAsync(IntPtr hwnd,int show);
        [DllImport("user32.dll")] static extern bool InvalidateRect(IntPtr h,IntPtr rect,bool erase);
        [DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern IntPtr CreateWindowEx(int ex,string cls,string text,int style,int x,int y,int w,int h,IntPtr parent,IntPtr menu,IntPtr inst,IntPtr param);
        [DllImport("user32.dll")] static extern bool DestroyWindow(IntPtr h);
        [DllImport("user32.dll")] static extern bool UpdateWindow(IntPtr h);
        [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr h);
        [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr h,IntPtr dc);
        [DllImport("gdi32.dll")] static extern uint GetPixel(IntPtr dc,int x,int y);
        [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr dc);
        [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleBitmap(IntPtr dc,int w,int h);
        [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc, IntPtr o);
        [DllImport("gdi32.dll")] static extern bool BitBlt(IntPtr dc,int x,int y,int w,int h,IntPtr source,int sx,int sy,uint rop);
        [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr o);
        [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
        [DllImport("dwmapi.dll")] static extern int DwmFlush();

        const uint NoSize=1,NoMove=2,NoActivate=16,AsyncPos=0x4000;
        const int Caption=2,Close=20;
        readonly Result report = new Result();
        readonly Stopwatch clock = Stopwatch.StartNew();
        readonly IntPtr[] viewers = new IntPtr[4];
        readonly bool[] closed = new bool[4];
        readonly int limit;
        readonly Process host;
        Rect work;
        bool holding;
        Probe(Process host,int timeout) {this.host=host;limit=timeout*1000;}
        sealed class CheckFailure : Exception {}
        void Require(bool ok,string code) {
            if(ok)return;
            report.reason=code;
            throw new CheckFailure();
        }
        void CheckTime() {
            Require(!host.HasExited,"host_exited");
            Require(clock.ElapsedMilliseconds<limit,"timeout");
        }
        void Wait(Func<bool> success,int millis,string error) {
            long until=clock.ElapsedMilliseconds+millis;
            while(!success()){
                CheckTime();
                Require(clock.ElapsedMilliseconds<until,error);
                Thread.Sleep(85);
            }
        }
        bool Owned(IntPtr h) {
            uint pid;
            return h!=IntPtr.Zero && GetWindowThreadProcessId(h,out pid)!=0 && pid==(uint)host.Id;
        }
        int Mark(IntPtr h) {
            if(!Owned(h))return -1;
            var buf=new StringBuilder(320);
            if(GetWindowText(h,buf,buf.Capacity)==0)return -1;
            string title=buf.ToString();
            for(int i=0;i<4;i++)if(title.Contains("MTW-0"+(i+1)))return i;
            return -1;
        }
        bool FindViewers(){
            var list=new IntPtr[4];
            int count=0;
            bool duplicate=false;
            EnumWindows(delegate(IntPtr h,IntPtr state) {
                if(!IsWindowVisible(h)||IsIconic(h))return true;
                int i=Mark(h);
                if(i<0)return true;
                if(list[i]!=IntPtr.Zero)duplicate=true;
                else{list[i]=h;count++;}
                return true;
            },IntPtr.Zero);
            Require(!duplicate,"duplicate_card");
            report.viewers=count;
            if(count!=4)return false;
            Array.Copy(list,viewers,4);
            return true;
        }
        IntPtr Viewer(int i) {
            CheckTime();
            IntPtr h=viewers[i];
            Require(!closed[i]&&IsWindowVisible(h)&&!IsIconic(h)&&Mark(h)==i,"wrong_viewer");
            return h;
        }
        IntPtr Picture(IntPtr h) {
            IntPtr image=IntPtr.Zero;
            EnumChildWindows(h,delegate(IntPtr child,IntPtr data){
                var name=new StringBuilder(128);
                GetClassName(child,name,name.Capacity);
                if(name.ToString()=="MeldowExtendedDisplayPicture"&&Owned(child)&&IsWindowVisible(child)){
                    image=child;return false;
                }
                return true;
            },IntPtr.Zero);
            return image;
        }
        Rect Bounds(IntPtr h){
            Rect r;
            Require(GetWindowRect(h,out r)&&r.W>0&&r.H>0,"no_bounds");
            return r;
        }
        bool Hit(IntPtr hwnd,Point p) {
            IntPtr child=WindowFromPoint(p);
            return child!=IntPtr.Zero&&GetAncestor(child,2)==hwnd;
        }
        int NonClient(IntPtr hwnd,Point p) {
            UIntPtr result;
            int packed=(p.X&65535)|((p.Y&65535)<<16);
            IntPtr status=SendMessageTimeout(hwnd,0x84,IntPtr.Zero,new IntPtr(packed),2,600,out result);
            Require(status!=IntPtr.Zero,"hit_test_timeout");
            return unchecked((int)result.ToUInt64());
        }
        Point Control(int slot,int code) {
            IntPtr h=Viewer(slot);
            Rect r=Bounds(h);
            Point client=new Point(0,0);
            Require(ClientToScreen(h,ref client),"no_caption");
            int height=client.Y-r.T;
            Require(height>=14&&height<190,"unknown_caption");
            int[] x=code==Close?new int[]{25,18,33,12,42}:new int[]{r.W*3/5,r.W*2/3,r.W/2,r.W*3/4};
            foreach(int y in new int[]{height*2/3,height/2,height*3/4}){
                foreach(int right in x){
                    Point p=new Point(r.R-right,r.T+y);
                    if(Hit(h,p)&&NonClient(h,p)==code)return p;
                }
            }
            Require(false,code==Close?"close_not_visible":"caption_not_visible");
            return client;
        }
        void Place(){
            Require(SystemParametersInfo(48,0,out work,0)&&work.W>=640&&work.H>=450,"small_desktop");
            for(int i=0;i<4;i++){
                IntPtr h=Viewer(i);Rect r=Bounds(h);
                int x=(i%2==0)?work.L+8:Math.Max(work.L,work.R-r.W-8);
                int y=(i<2)?work.T+8:Math.Max(work.T,work.B-r.H-8);
                Require(SetWindowPos(h,IntPtr.Zero,x,y,0,0,NoSize|NoActivate|AsyncPos),"position_failed");
            }
            Thread.Sleep(450);
        }
        void BringToTop(int slot) {
            IntPtr h=Viewer(slot);
            // Arrange the overlap only. A real click must activate the window.
            Require(SetWindowPos(h,IntPtr.Zero,0,0,0,0,NoSize|NoMove|NoActivate|AsyncPos),"raise_failed");
            Wait(delegate(){
                Rect r=Bounds(h);
                return Hit(h,new Point(r.L+r.W/2,r.T+r.H/2));
            },2200,"covered");
            Thread.Sleep(80);
        }
        static bool Expected(int id,int r,int g,int b){
            switch(id){
                case 0:return r>100 && r>g+55 && r>b+55;
                case 1:return g>100 && g>r+55 && g>b+55;
                case 2:return b>100 && b>g+55 && b>r+55;
                case 3:return r>105 && g>105 && r>b+55 && g>b+55;
                default:return false;
            }
        }
        static int Matches(IntPtr window,Point center,int slot) {
            IntPtr dc=GetDC(window);
            if(dc==IntPtr.Zero)return 0;
            int count=0;
            try{
                for(int y=-24;y<=24;y+=12)for(int x=-24;x<=24;x+=12){
                    uint c=GetPixel(dc,center.X+x,center.Y+y);
                    if(c!=0xffffffff&&Expected(slot,(int)(c&255),(int)((c>>8)&255),(int)((c>>16)&255)))count++;
                }
            }finally{ ReleaseDC(window,dc); }
            return count;
        }
        static bool ReadCenter(Point center,int slot,out int count,out int black){
            count=black=0;
            IntPtr zero=IntPtr.Zero;
            IntPtr screen=GetDC(zero);
            if(screen==zero)return false;
            IntPtr dc=zero,bitmap=zero,old=zero;
            try{
                // A small, transient GPU readback. Never persist, log or upload screen pixels.
                dc=CreateCompatibleDC(screen);
                bitmap=CreateCompatibleBitmap(screen,49,49);
                if(dc==zero||bitmap==zero)return false;
                old=SelectObject(dc,bitmap);
                if(old==zero||old==new IntPtr(-1))return false;
                if(!BitBlt(dc,0,0,49,49,screen,center.X-24,center.Y-24,0x40CC0020))return false;
                for(int y=0;y<49;y+=12)for(int x=0;x<49;x+=12){
                    uint c=GetPixel(dc,x,y);
                    if(c==0xffffffff)return false;
                    int r=(int)(c&255),g=(int)((c>>8)&255),b=(int)((c>>16)&255);
                    if(Expected(slot,r,g,b))count++;
                    if(r<36&&g<36&&b<36)black++;
                }
                return true;
            }finally{
                if(old!=zero&&old!=new IntPtr(-1))SelectObject(dc,old);
                if(bitmap!=zero)DeleteObject(bitmap);
                if(dc!=zero)DeleteDC(dc);
                ReleaseDC(zero,screen);
            }
        }
        // This runs only after a failed check. A diagnostic change cannot
        // turn a failed product run into a pass.
        void Diagnose(IntPtr picture,Point center,int slot){
            report.layered=(GetWindowLongW(picture,-20)&0x80000)!=0;
            IntPtr parent=GetAncestor(picture,1);
            EnumChildWindows(parent,delegate(IntPtr h,IntPtr data){
                if(h!=picture&&GetAncestor(h,1)==parent&&Owned(h)&&IsWindowVisible(h))ShowWindowAsync(h,0);
                return true;
            },IntPtr.Zero);
            InvalidateRect(picture,IntPtr.Zero,false);
            Thread.Sleep(500);
            DwmFlush();
            int n,dark;
            report.content_after_hiding_webview=ReadCenter(center,slot,out n,out dark)&&n>=21;
            // SS_WHITERECT on a temporary non-activating test window.
            IntPtr reference=CreateWindowEx(0x8000088,"STATIC","",unchecked((int)0x90000006),center.X-48,center.Y-48,96,96,
                IntPtr.Zero,IntPtr.Zero,IntPtr.Zero,IntPtr.Zero);
            if(reference!=IntPtr.Zero){
                try{
                    UpdateWindow(reference);Thread.Sleep(250);DwmFlush();
                    IntPtr dc=GetDC(IntPtr.Zero);
                    uint c=GetPixel(dc,center.X,center.Y);
                    ReleaseDC(IntPtr.Zero,dc);
                    report.reference_visible=c!=0xffffffff&&(c&255)>200&&((c>>8)&255)>200&&((c>>16)&255)>200;
                }finally{DestroyWindow(reference);}
            }
        }
        Point VerifyPicture(int i,int wait) {
            IntPtr h=Viewer(i);
            int consecutive=0;
            Point center=new Point(0,0);
            Wait(delegate(){
                IntPtr picture=Picture(h);
                if(picture==IntPtr.Zero){consecutive=0;return false;}
                Rect r=Bounds(picture);
                center=new Point(r.L+r.W/2,r.T+r.H/2);
                if(r.W<160||r.H<120||!Hit(h,center)){consecutive=0;return false;}
                DwmFlush();
                int n,dark;
                if(!ReadCenter(center,i,out n,out dark)){report.failed_reads++;consecutive=0;return false;}
                if(n<21){
                    if(dark>=21)report.dark_samples++;else report.mismatches++;
                    if(Matches(picture,new Point(r.W/2,r.H/2),i)>=21)report.child_matches++;
                    if(GetWindow(picture,3)!=IntPtr.Zero)report.higher_siblings++;
                    report.direct_screen_checks++;
                    if(report.direct_screen_checks-report.direct_screen_matches>=4){
                        Diagnose(picture,center,i);
                        Require(false,"no_stable_matching_video");
                    }
                    IntPtr dc=GetDC(IntPtr.Zero);
                    uint color=GetPixel(dc,center.X,center.Y);
                    if(color==0)report.exact_black++;
                    if(color==0x80808)report.stage_backdrop++;
                    ReleaseDC(IntPtr.Zero,dc);
                    if(Matches(IntPtr.Zero,center,i)<21){consecutive=0;return false;}
                    report.direct_screen_matches++;
                }
                return ++consecutive>=2;
            },wait,"no_stable_matching_video");
            report.picture_checks++;
            return center;
        }
        static bool SendButton(bool down) {
            Input data=new Input();
            data.mouse.flags=down?2u:4u;
            return SendInput(1,new Input[]{data},Marshal.SizeOf(typeof(Input)))==1;
        }
        void Down(int i,Point point,int expected) {
            IntPtr h=Viewer(i);
            Require((GetAsyncKeyState(1)&0x8000)==0,"mouse_in_use");
            Require(SetCursorPos(point.X,point.Y),"pointer_blocked");
            Thread.Sleep(65);
            Point actual;
            Require(GetCursorPos(out actual)&&Math.Abs(actual.X-point.X)<=1&&Math.Abs(actual.Y-point.Y)<=1&&Hit(h,actual),"target_changed");
            if(expected!=0)Require(NonClient(h,actual)==expected,"control_changed");
            Require(SendButton(true),"press_failed");
            holding=true;
            Thread.Sleep(85);
        }
        void Up() {
            if(!holding)return;
            Require(SendButton(false),"release_failed");
            holding=false;
        }
        void Activate(int slot) {
            report.stage="focus";report.slot=slot+1;
            BringToTop(slot);
            IntPtr h=Viewer(slot);IntPtr was=GetForegroundWindow();
            Down(slot,Control(slot,Caption),Caption);
            Up();
            Wait(delegate(){return GetForegroundWindow()==h;},1900,"focus_failed");
            if(was!=h)report.focus_changes++;
            report.stage="video";
            Point center=VerifyPicture(slot,18000);
            report.stage="click";
            Down(slot,center,0);Up();
            Require(GetForegroundWindow()==h,"picture_lost_focus");
            report.picture_clicks++;
        }
        void Drag(int slot) {
            report.stage="drag";
            IntPtr h=Viewer(slot);
            Rect start=Bounds(h);
            Rect[] other=new Rect[4];
            for(int i=0;i<4;i++)if(i!=slot)other[i]=Bounds(Viewer(i));
            Point from=Control(slot,Caption);
            int dx=(start.L+start.R<work.L+work.R)?68:-68;
            int dy=(start.T+start.B<work.T+work.B)?34:-34;
            if(from.X+dx<work.L+20||from.X+dx>work.R-20)dx=-dx;
            if(from.Y+dy<work.T+20||from.Y+dy>work.B-20)dy=-dy;
            Down(slot,from,Caption);
            try{
                for(int k=1;k<=17;k++){
                    Require(GetForegroundWindow()==h,"drag_focus_lost");
                    Require(SetCursorPos(from.X+dx*k/17,from.Y+dy*k/17),"drag_pointer_blocked");
                    Thread.Sleep(15);
                }
            }finally{Up();}
            Wait(delegate(){
                Rect end=Bounds(h);
                return Math.Abs(end.L-start.L)>=36&&Math.Abs(end.L-start.L-dx)<=16;
            },2200,"not_moved");
            report.title_drags++;
            for(int i=0;i<4;i++)if(i!=slot){
                Rect r=Bounds(Viewer(i));
                Require(Math.Abs(r.L-other[i].L)<4&&Math.Abs(r.T-other[i].T)<4,"sibling_moved");
                report.peer_position_checks++;
            }
            report.stage="after_drag";
            VerifyPicture(slot,3600);
        }
        void CloseOne(int slot){
            report.stage="close";report.slot=slot+1;
            IntPtr h=Viewer(slot);
            BringToTop(slot);
            Down(slot,Control(slot,Close),Close);Up();
            Wait(delegate(){return !IsWindow(h)||!IsWindowVisible(h);},8000,"still_visible");
            closed[slot]=true;report.closed++;
            report.stage="survivor";
            for(int j=0;j<4;j++)if(!closed[j]){
                report.slot=j+1;BringToTop(j);VerifyPicture(j,4200);report.survivors++;
            }
        }
        Result Run() {
            IntPtr prev=SetThreadDpiAwarenessContext(new IntPtr(-4));
            Point origin;bool saved=GetCursorPos(out origin);
            try{
                Require(saved,"desktop_unavailable");
                Require(String.Equals(host.ProcessName,"meldow",StringComparison.OrdinalIgnoreCase),"wrong_process");
                Require((GetAsyncKeyState(1)&0x8000)==0,"mouse_in_use");
                report.stage="enumerate";
                Wait(FindViewers,30000,"four_viewers_not_found");
                report.stage="place";
                Place();
                for(int i=0;i<4;i++){Activate(i);Drag(i);}
                Require(report.focus_changes>=3,"focus_did_not_move");
                foreach(int i in new int[]{0,2,1,3})CloseOne(i);
                report.slot=0;report.stage="complete";report.status="passed";report.reason="ok";
            }catch(CheckFailure){}catch(Exception){report.reason="probe_exception";}
            finally{
                if(holding)SendButton(false);
                if(saved)SetCursorPos(origin.X,origin.Y);
                if(prev!=IntPtr.Zero)SetThreadDpiAwarenessContext(prev);
                report.elapsed_ms=(int)clock.ElapsedMilliseconds;
            }
            return report;
        }
        public static Result Verify(int pid,int seconds) {
            using(Process process=Process.GetProcessById(pid)){
                return new Probe(process,seconds).Run();
            }
        }
        public static bool SelfTest(){
            return Marshal.SizeOf(typeof(Input))==(IntPtr.Size==8?40:28)
                && Expected(0,192,60,40)&&Expected(1,44,175,70)&&Expected(2,40,50,175)
                && Expected(3,208,206,52)&&!Expected(2,20,22,23)&&!Expected(1,203,211,32);
        }
    }
}

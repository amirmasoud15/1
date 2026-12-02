//! Win32 API layer + NT-style syscall bridge — implemented from scratch in Rust.
//!
//! Instead of loading real Windows DLLs (which is what Wine does), Simorgh
//! resolves a PE's imports to *thunks*: small synthetic addresses in a reserved
//! region (0x0000_7F00_0000_0000). When the guest CALLs one of these addresses,
//! the CPU dispatches to a native Rust implementation of the API. This is the
//! same architectural idea as FEX's thunking and Hangover's DLL boundary, but
//! built natively and unified with the interpreter — no external components.
//!
//! Windows x64 calling convention: RCX, RDX, R8, R9 (then stack).
//! Simorgh syscall bridge:        RAX = nr, args RDI, RSI, RDX, R10, R8, R9.

use std::io::Write;

use crate::cpu::{Cpu, RAX, RCX, RDX, RDI, RSI, RSP};
use crate::error::{Error, Result};
use crate::memory::PAGE;
use crate::pe::PeFile;
use crate::sched::{now_ns, SyncObj, ThreadState, WaitKind, INFINITE, WAIT_TIMEOUT, WAIT_FAILED};

pub const THUNK_BASE: u64 = 0x0000_7F00_0000_0000;
/// 32-bit guests cannot address THUNK_BASE, so they use a low reserved region.
pub const THUNK_BASE32: u64 = 0x7F00_0000;
pub const THUNK_STRIDE: u64 = 16;

// Built-in thunk ids (address = THUNK_BASE + id * THUNK_STRIDE)
pub const TH_WRITEFILE: u32 = 0;
pub const TH_EXITPROCESS: u32 = 1;
pub const TH_GETLASTERROR: u32 = 2;
pub const TH_SETLASTERROR: u32 = 3;
pub const TH_GETSTDHANDLE: u32 = 4;
pub const TH_VIRTUALALLOC: u32 = 5;
pub const TH_VIRTUALFREE: u32 = 6;
pub const TH_GETMODULEHANDLEA: u32 = 7;
pub const TH_GETMODULEHANDLEW: u32 = 8;
pub const TH_GETPROCESSHEAP: u32 = 9;
pub const TH_HEAPALLOC: u32 = 10;
pub const TH_HEAPFREE: u32 = 11;
// Timing / frame-pacing APIs (what a game loop needs).
pub const TH_QUERYPERFCOUNTER: u32 = 12;
pub const TH_QUERYPERFFREQ: u32 = 13;
pub const TH_GETTICKCOUNT64: u32 = 14;
pub const TH_GETTICKCOUNT: u32 = 15;
pub const TH_SLEEP: u32 = 16;
pub const TH_GETASYNCKEYSTATE: u32 = 17;
// Simorgh display extension (simorgh.dll) — software framebuffer present loop.
pub const TH_DISP_INIT: u32 = 18;
pub const TH_DISP_PRESENT: u32 = 19;
pub const TH_DISP_KEYS: u32 = 20;
// File I/O (asset loading) + system information — what a real program needs to start.
pub const TH_CREATEFILEA: u32 = 21;
pub const TH_CREATEFILEW: u32 = 22;
pub const TH_READFILE: u32 = 23;
pub const TH_SETFILEPOINTER: u32 = 24;
pub const TH_GETFILESIZE: u32 = 25;
pub const TH_CLOSEHANDLE: u32 = 26;
pub const TH_FLUSHFILEBUFFERS: u32 = 27;
pub const TH_GETSYSTEMINFO: u32 = 28;
pub const TH_GETVERSIONEXA: u32 = 29;
pub const TH_ISPROCESSORFEATUREPRESENT: u32 = 30;
pub const TH_GETCURRENTPROCESSID: u32 = 31;
pub const TH_GETCURRENTTHREADID: u32 = 32;
pub const TH_ISDEBUGGERPRESENT: u32 = 33;
pub const TH_SETUNHANDLEDEXCEPTIONFILTER: u32 = 34;
pub const TH_OUTPUTDEBUGSTRINGA: u32 = 35;
pub const TH_GETSYSTEMTIMEASFILETIME: u32 = 36;
pub const TH_GETMODULEFILENAMEA: u32 = 37;
pub const TH_GETCOMMANDLINEA: u32 = 38;
pub const TH_VIRTUALPROTECT: u32 = 39;
pub const TH_GETCURRENTPROCESS: u32 = 40;
pub const TH_GETCURRENTTHREAD: u32 = 41;
// Internal sentinels (never imported by name).
pub const TH_THREAD_EXIT: u32 = 42;      // thread proc RET target: ExitThread(RAX)
pub const TH_CALLBACK_RETURN: u32 = 43;  // call_guest return sentinel (no-op)
// Threads + synchronization.
pub const TH_CREATETHREAD: u32 = 44;
pub const TH_EXITTHREAD: u32 = 45;
pub const TH_RESUMETHREAD: u32 = 46;
pub const TH_SUSPENDTHREAD: u32 = 47;
pub const TH_SWITCHTOTHREAD: u32 = 48;
pub const TH_SLEEPEX: u32 = 49;
pub const TH_WAITFORSINGLEOBJECT: u32 = 50;
pub const TH_WAITFORSINGLEOBJECTEX: u32 = 51;
pub const TH_WAITFORMULTIPLEOBJECTS: u32 = 52;
pub const TH_CREATEEVENTA: u32 = 53;
pub const TH_CREATEEVENTW: u32 = 54;
pub const TH_SETEVENT: u32 = 55;
pub const TH_RESETEVENT: u32 = 56;
pub const TH_PULSEEVENT: u32 = 57;
pub const TH_CREATEMUTEXA: u32 = 58;
pub const TH_CREATEMUTEXW: u32 = 59;
pub const TH_RELEASEMUTEX: u32 = 60;
pub const TH_CREATESEMAPHOREA: u32 = 61;
pub const TH_CREATESEMAPHOREW: u32 = 62;
pub const TH_RELEASESEMAPHORE: u32 = 63;
pub const TH_INITCRITICALSECTION: u32 = 64;
pub const TH_INITCRITICALSECTIONANDSPINCOUNT: u32 = 65;
pub const TH_ENTERCRITICALSECTION: u32 = 66;
pub const TH_LEAVECRITICALSECTION: u32 = 67;
pub const TH_DELETECRITICALSECTION: u32 = 68;
pub const TH_TRYENTERCRITICALSECTION: u32 = 69;
pub const TH_TLSALLOC: u32 = 70;
pub const TH_TLSFREE: u32 = 71;
pub const TH_TLSGETVALUE: u32 = 72;
pub const TH_TLSSETVALUE: u32 = 73;
pub const TH_INTERLOCKEDINCREMENT: u32 = 74;
pub const TH_INTERLOCKEDDECREMENT: u32 = 75;
pub const TH_INTERLOCKEDEXCHANGE: u32 = 76;
pub const TH_INTERLOCKEDCOMPAREEXCHANGE: u32 = 77;
pub const TH_INTERLOCKEDEXCHANGEADD: u32 = 78;
pub const TH_GETEXITCODETHREAD: u32 = 79;
// SEH (x86 FS:[0] chain).
pub const TH_RAISEEXCEPTION: u32 = 80;
pub const TH_RTLUNWIND: u32 = 81;
// Win32 windowing + message loop (user32).
pub const TH_REGISTERCLASSEXA: u32 = 82;
pub const TH_REGISTERCLASSEXW: u32 = 83;
pub const TH_CREATEWINDOWEXA: u32 = 84;
pub const TH_CREATEWINDOWEXW: u32 = 85;
pub const TH_DEFWINDOWPROCA: u32 = 86;
pub const TH_DEFWINDOWPROCW: u32 = 87;
pub const TH_DESTROYWINDOW: u32 = 88;
pub const TH_SHOWWINDOW: u32 = 89;
pub const TH_UPDATEWINDOW: u32 = 90;
pub const TH_GETMESSAGEA: u32 = 91;
pub const TH_GETMESSAGEW: u32 = 92;
pub const TH_PEEKMESSAGEA: u32 = 93;
pub const TH_PEEKMESSAGEW: u32 = 94;
pub const TH_TRANSLATEMESSAGE: u32 = 95;
pub const TH_DISPATCHMESSAGEA: u32 = 96;
pub const TH_DISPATCHMESSAGEW: u32 = 97;
pub const TH_POSTQUITMESSAGE: u32 = 98;
pub const TH_POSTMESSAGEA: u32 = 99;
pub const TH_SENDMESSAGEA: u32 = 100;
pub const TH_GETCLIENTRECT: u32 = 101;
pub const TH_GETWINDOWRECT: u32 = 102;
pub const TH_SETWINDOWPOS: u32 = 103;
pub const TH_MOVEWINDOW: u32 = 104;
pub const TH_GETSYSTEMMETRICS: u32 = 105;
pub const TH_SETWINDOWLONGA: u32 = 106;
pub const TH_GETWINDOWLONGA: u32 = 107;
pub const TH_SETWINDOWTEXTA: u32 = 108;
pub const TH_GETWINDOWTEXTA: u32 = 109;
pub const TH_LOADCURSORA: u32 = 110;
pub const TH_LOADICONA: u32 = 111;
pub const TH_SETCURSOR: u32 = 112;
pub const TH_SHOWCURSOR: u32 = 113;
pub const TH_MESSAGEBOXA: u32 = 114;
pub const TH_INVALIDATERECT: u32 = 115;
pub const TH_BEGINPAINT: u32 = 116;
pub const TH_ENDPAINT: u32 = 117;
pub const TH_GETDC: u32 = 118;
pub const TH_RELEASEDC: u32 = 119;
pub const TH_ADJUSTWINDOWRECT: u32 = 120;
pub const TH_CLIENTTOSCREEN: u32 = 121;
pub const TH_SCREENTOCLIENT: u32 = 122;
pub const TH_SETFOREGROUNDWINDOW: u32 = 123;
pub const TH_SETFOCUS: u32 = 124;
pub const TH_GETFOREGROUNDWINDOW: u32 = 125;
pub const TH_CHANGEDISPLAYSETTINGSA: u32 = 126;
pub const TH_ENUMDISPLAYSETTINGSA: u32 = 127;
// Loader / dynamic linking (stage 1)
pub const TH_LOADLIBRARYA: u32 = 128;
pub const TH_LOADLIBRARYW: u32 = 129;
pub const TH_LOADLIBRARYEXA: u32 = 130;
pub const TH_LOADLIBRARYEXW: u32 = 131;
pub const TH_GETPROCADDRESS: u32 = 132;
pub const TH_FREELIBRARY: u32 = 133;
pub const TH_GETMODULEHANDLEEXA: u32 = 134;
pub const TH_GETMODULEHANDLEEXW: u32 = 135;
pub const TH_GETMODULEFILENAMEA: u32 = 136;
pub const TH_GETMODULEFILENAMEW: u32 = 137;
pub const TH_DISABLETHREADLIBRARYCALLS: u32 = 138;
// GDI32 (stage 4)
pub const TH_CREATECOMPATIBLEDC: u32 = 139;
pub const TH_CREATEDIBSECTION: u32 = 140;
pub const TH_SELECTOBJECT: u32 = 141;
pub const TH_DELETEOBJECT: u32 = 142;
pub const TH_DELETEDC: u32 = 143;
pub const TH_BITBLT: u32 = 144;
pub const TH_STRETCHBLT: u32 = 145;
pub const TH_PATBLT: u32 = 146;
pub const TH_SETPIXEL: u32 = 147;
pub const TH_GETPIXEL: u32 = 148;
pub const TH_TEXTOUTA: u32 = 149;
pub const TH_SETCOLOR: u32 = 150;
pub const TH_SETBKCOLOR: u32 = 151;
pub const TH_GETSTOCKOBJECT: u32 = 152;
pub const TH_CREATESOLIDBRUSH: u32 = 153;
pub const TH_CREATECOMPATIBLEBITMAP: u32 = 154;
pub const TH_GETOBJECTA: u32 = 155;
pub const TH_SETSTRETCHBLTMODE: u32 = 156;
pub const TH_GETDEVICECAPS: u32 = 157;
// DirectDraw exports (stage 4)
pub const TH_DDRAWCREATE: u32 = 160;
pub const TH_DDRAWCREATEEX: u32 = 161;
pub const TH_DDRAWENUMERATEA: u32 = 162;
pub const TH_DDRAWENUMERATEEXA: u32 = 163;
pub const TH_DIRECT3DCREATE9: u32 = 164;
pub const TH_DIRECTSOUNDCREATE8: u32 = 165;
pub const TH_DIRECTSOUNDENUMERATEA: u32 = 166;
pub const TH_XAUDIO2CREATE: u32 = 167;
pub const TH_WAVEOUTOPEN: u32 = 168;
pub const TH_WAVEOUTCLOSE: u32 = 169;
pub const TH_WAVEOUTPREPARE: u32 = 170;
pub const TH_WAVEOUTUNPREPARE: u32 = 171;
pub const TH_WAVEOUTWRITE: u32 = 172;
pub const TH_WAVEOUTRESET: u32 = 173;
pub const TH_WAVEOUTGETPOSITION: u32 = 174;
pub const TH_WAVEOUTGETNUMDEVS: u32 = 175;
pub const TH_PLAYSOUNDA: u32 = 176;
pub const TH_TIMEGETTIME: u32 = 177;
pub const TH_WAVEOUTSETVOLUME: u32 = 178;
pub const TH_GETKEYSTATE: u32 = 179;
pub const TH_GETKEYBOARDSTATE: u32 = 180;
pub const TH_GETCURSORPOS: u32 = 181;
pub const TH_SETCURSORPOS: u32 = 182;
pub const TH_CLIPCURSOR: u32 = 183;
pub const TH_GETCLIPCURSOR: u32 = 184;
pub const TH_MAPVIRTUALKEYA: u32 = 185;
pub const TH_MAPVIRTUALKEYW: u32 = 186;
pub const TH_SETCAPTURE: u32 = 187;
pub const TH_RELEASECAPTURE: u32 = 188;
pub const TH_GETCAPTURE: u32 = 189;
pub const TH_GETDOUBLECLICKTIME: u32 = 190;
pub const TH_VKKEYSCANA: u32 = 191;
pub const TH_GETKEYBOARDLAYOUT: u32 = 192;
pub const TH_REGISTERRAWINPUTDEVICES: u32 = 193;
pub const TH_GETRAWINPUTDATA: u32 = 194;
pub const TH_DIRECTINPUT8CREATE: u32 = 195;
pub const TH_XINPUTGETSTATE: u32 = 196;
pub const TH_XINPUTSETSTATE: u32 = 197;
pub const TH_XINPUTGETCAPABILITIES: u32 = 198;
pub const TH_XINPUTENABLE: u32 = 199;

pub const STUB_BASE: u32 = 1000;
const FAKE_HEAP: u64 = 0x00AA_0000;

const BUILTINS: &[(u32, &str)] = &[
    (TH_WRITEFILE, "kernel32!WriteFile"),
    (TH_EXITPROCESS, "kernel32!ExitProcess"),
    (TH_GETLASTERROR, "kernel32!GetLastError"),
    (TH_SETLASTERROR, "kernel32!SetLastError"),
    (TH_GETSTDHANDLE, "kernel32!GetStdHandle"),
    (TH_VIRTUALALLOC, "kernel32!VirtualAlloc"),
    (TH_VIRTUALFREE, "kernel32!VirtualFree"),
    (TH_GETMODULEHANDLEA, "kernel32!GetModuleHandleA"),
    (TH_GETMODULEHANDLEW, "kernel32!GetModuleHandleW"),
    (TH_GETPROCESSHEAP, "kernel32!GetProcessHeap"),
    (TH_HEAPALLOC, "kernel32!HeapAlloc"),
    (TH_HEAPFREE, "kernel32!HeapFree"),
    (TH_QUERYPERFCOUNTER, "kernel32!QueryPerformanceCounter"),
    (TH_QUERYPERFFREQ, "kernel32!QueryPerformanceFrequency"),
    (TH_GETTICKCOUNT64, "kernel32!GetTickCount64"),
    (TH_GETTICKCOUNT, "kernel32!GetTickCount"),
    (TH_SLEEP, "kernel32!Sleep"),
    (TH_GETASYNCKEYSTATE, "user32!GetAsyncKeyState"),
    (TH_DISP_INIT, "simorgh!SimorghInit"),
    (TH_DISP_PRESENT, "simorgh!SimorghPresent"),
    (TH_DISP_KEYS, "simorgh!SimorghGetKeys"),
    (TH_CREATEFILEA, "kernel32!CreateFileA"),
    (TH_CREATEFILEW, "kernel32!CreateFileW"),
    (TH_READFILE, "kernel32!ReadFile"),
    (TH_SETFILEPOINTER, "kernel32!SetFilePointer"),
    (TH_GETFILESIZE, "kernel32!GetFileSize"),
    (TH_CLOSEHANDLE, "kernel32!CloseHandle"),
    (TH_FLUSHFILEBUFFERS, "kernel32!FlushFileBuffers"),
    (TH_GETSYSTEMINFO, "kernel32!GetSystemInfo"),
    (TH_GETVERSIONEXA, "kernel32!GetVersionExA"),
    (TH_ISPROCESSORFEATUREPRESENT, "kernel32!IsProcessorFeaturePresent"),
    (TH_GETCURRENTPROCESSID, "kernel32!GetCurrentProcessId"),
    (TH_GETCURRENTTHREADID, "kernel32!GetCurrentThreadId"),
    (TH_ISDEBUGGERPRESENT, "kernel32!IsDebuggerPresent"),
    (TH_SETUNHANDLEDEXCEPTIONFILTER, "kernel32!SetUnhandledExceptionFilter"),
    (TH_OUTPUTDEBUGSTRINGA, "kernel32!OutputDebugStringA"),
    (TH_GETSYSTEMTIMEASFILETIME, "kernel32!GetSystemTimeAsFileTime"),
    (TH_GETMODULEFILENAMEA, "kernel32!GetModuleFileNameA"),
    (TH_GETCOMMANDLINEA, "kernel32!GetCommandLineA"),
    (TH_VIRTUALPROTECT, "kernel32!VirtualProtect"),
    (TH_GETCURRENTPROCESS, "kernel32!GetCurrentProcess"),
    (TH_GETCURRENTTHREAD, "kernel32!GetCurrentThread"),
    (TH_THREAD_EXIT, "kernel32!_thread_exit_trampoline"),
    (TH_CALLBACK_RETURN, "kernel32!_callback_return"),
    (TH_CREATETHREAD, "kernel32!CreateThread"),
    (TH_EXITTHREAD, "kernel32!ExitThread"),
    (TH_RESUMETHREAD, "kernel32!ResumeThread"),
    (TH_SUSPENDTHREAD, "kernel32!SuspendThread"),
    (TH_SWITCHTOTHREAD, "kernel32!SwitchToThread"),
    (TH_SLEEPEX, "kernel32!SleepEx"),
    (TH_WAITFORSINGLEOBJECT, "kernel32!WaitForSingleObject"),
    (TH_WAITFORSINGLEOBJECTEX, "kernel32!WaitForSingleObjectEx"),
    (TH_WAITFORMULTIPLEOBJECTS, "kernel32!WaitForMultipleObjects"),
    (TH_CREATEEVENTA, "kernel32!CreateEventA"),
    (TH_CREATEEVENTW, "kernel32!CreateEventW"),
    (TH_SETEVENT, "kernel32!SetEvent"),
    (TH_RESETEVENT, "kernel32!ResetEvent"),
    (TH_PULSEEVENT, "kernel32!PulseEvent"),
    (TH_CREATEMUTEXA, "kernel32!CreateMutexA"),
    (TH_CREATEMUTEXW, "kernel32!CreateMutexW"),
    (TH_RELEASEMUTEX, "kernel32!ReleaseMutex"),
    (TH_CREATESEMAPHOREA, "kernel32!CreateSemaphoreA"),
    (TH_CREATESEMAPHOREW, "kernel32!CreateSemaphoreW"),
    (TH_RELEASESEMAPHORE, "kernel32!ReleaseSemaphore"),
    (TH_INITCRITICALSECTION, "kernel32!InitializeCriticalSection"),
    (TH_INITCRITICALSECTIONANDSPINCOUNT, "kernel32!InitializeCriticalSectionAndSpinCount"),
    (TH_ENTERCRITICALSECTION, "kernel32!EnterCriticalSection"),
    (TH_LEAVECRITICALSECTION, "kernel32!LeaveCriticalSection"),
    (TH_DELETECRITICALSECTION, "kernel32!DeleteCriticalSection"),
    (TH_TRYENTERCRITICALSECTION, "kernel32!TryEnterCriticalSection"),
    (TH_TLSALLOC, "kernel32!TlsAlloc"),
    (TH_TLSFREE, "kernel32!TlsFree"),
    (TH_TLSGETVALUE, "kernel32!TlsGetValue"),
    (TH_TLSSETVALUE, "kernel32!TlsSetValue"),
    (TH_INTERLOCKEDINCREMENT, "kernel32!InterlockedIncrement"),
    (TH_INTERLOCKEDDECREMENT, "kernel32!InterlockedDecrement"),
    (TH_INTERLOCKEDEXCHANGE, "kernel32!InterlockedExchange"),
    (TH_INTERLOCKEDCOMPAREEXCHANGE, "kernel32!InterlockedCompareExchange"),
    (TH_INTERLOCKEDEXCHANGEADD, "kernel32!InterlockedExchangeAdd"),
    (TH_GETEXITCODETHREAD, "kernel32!GetExitCodeThread"),
    (TH_RAISEEXCEPTION, "kernel32!RaiseException"),
    (TH_RTLUNWIND, "ntdll!RtlUnwind"),
    (TH_REGISTERCLASSEXA, "user32!RegisterClassExA"),
    (TH_REGISTERCLASSEXW, "user32!RegisterClassExW"),
    (TH_CREATEWINDOWEXA, "user32!CreateWindowExA"),
    (TH_CREATEWINDOWEXW, "user32!CreateWindowExW"),
    (TH_DEFWINDOWPROCA, "user32!DefWindowProcA"),
    (TH_DEFWINDOWPROCW, "user32!DefWindowProcW"),
    (TH_DESTROYWINDOW, "user32!DestroyWindow"),
    (TH_SHOWWINDOW, "user32!ShowWindow"),
    (TH_UPDATEWINDOW, "user32!UpdateWindow"),
    (TH_GETMESSAGEA, "user32!GetMessageA"),
    (TH_GETMESSAGEW, "user32!GetMessageW"),
    (TH_PEEKMESSAGEA, "user32!PeekMessageA"),
    (TH_PEEKMESSAGEW, "user32!PeekMessageW"),
    (TH_TRANSLATEMESSAGE, "user32!TranslateMessage"),
    (TH_DISPATCHMESSAGEA, "user32!DispatchMessageA"),
    (TH_DISPATCHMESSAGEW, "user32!DispatchMessageW"),
    (TH_POSTQUITMESSAGE, "user32!PostQuitMessage"),
    (TH_POSTMESSAGEA, "user32!PostMessageA"),
    (TH_SENDMESSAGEA, "user32!SendMessageA"),
    (TH_GETCLIENTRECT, "user32!GetClientRect"),
    (TH_GETWINDOWRECT, "user32!GetWindowRect"),
    (TH_SETWINDOWPOS, "user32!SetWindowPos"),
    (TH_MOVEWINDOW, "user32!MoveWindow"),
    (TH_GETSYSTEMMETRICS, "user32!GetSystemMetrics"),
    (TH_SETWINDOWLONGA, "user32!SetWindowLongA"),
    (TH_GETWINDOWLONGA, "user32!GetWindowLongA"),
    (TH_SETWINDOWTEXTA, "user32!SetWindowTextA"),
    (TH_GETWINDOWTEXTA, "user32!GetWindowTextA"),
    (TH_LOADCURSORA, "user32!LoadCursorA"),
    (TH_LOADICONA, "user32!LoadIconA"),
    (TH_SETCURSOR, "user32!SetCursor"),
    (TH_SHOWCURSOR, "user32!ShowCursor"),
    (TH_MESSAGEBOXA, "user32!MessageBoxA"),
    (TH_INVALIDATERECT, "user32!InvalidateRect"),
    (TH_BEGINPAINT, "user32!BeginPaint"),
    (TH_ENDPAINT, "user32!EndPaint"),
    (TH_GETDC, "user32!GetDC"),
    (TH_RELEASEDC, "user32!ReleaseDC"),
    (TH_ADJUSTWINDOWRECT, "user32!AdjustWindowRect"),
    (TH_CLIENTTOSCREEN, "user32!ClientToScreen"),
    (TH_SCREENTOCLIENT, "user32!ScreenToClient"),
    (TH_SETFOREGROUNDWINDOW, "user32!SetForegroundWindow"),
    (TH_SETFOCUS, "user32!SetFocus"),
    (TH_GETFOREGROUNDWINDOW, "user32!GetForegroundWindow"),
    (TH_CHANGEDISPLAYSETTINGSA, "user32!ChangeDisplaySettingsA"),
    (TH_ENUMDISPLAYSETTINGSA, "user32!EnumDisplaySettingsA"),
    (TH_LOADLIBRARYA, "kernel32!LoadLibraryA"),
    (TH_LOADLIBRARYW, "kernel32!LoadLibraryW"),
    (TH_LOADLIBRARYEXA, "kernel32!LoadLibraryExA"),
    (TH_LOADLIBRARYEXW, "kernel32!LoadLibraryExW"),
    (TH_GETPROCADDRESS, "kernel32!GetProcAddress"),
    (TH_FREELIBRARY, "kernel32!FreeLibrary"),
    (TH_GETMODULEHANDLEEXA, "kernel32!GetModuleHandleExA"),
    (TH_GETMODULEHANDLEEXW, "kernel32!GetModuleHandleExW"),
    (TH_GETMODULEFILENAMEA, "kernel32!GetModuleFileNameA"),
    (TH_GETMODULEFILENAMEW, "kernel32!GetModuleFileNameW"),
    (TH_DISABLETHREADLIBRARYCALLS, "kernel32!DisableThreadLibraryCalls"),
    (TH_CREATECOMPATIBLEDC, "gdi32!CreateCompatibleDC"),
    (TH_CREATEDIBSECTION, "gdi32!CreateDIBSection"),
    (TH_SELECTOBJECT, "gdi32!SelectObject"),
    (TH_DELETEOBJECT, "gdi32!DeleteObject"),
    (TH_DELETEDC, "gdi32!DeleteDC"),
    (TH_BITBLT, "gdi32!BitBlt"),
    (TH_STRETCHBLT, "gdi32!StretchBlt"),
    (TH_PATBLT, "gdi32!PatBlt"),
    (TH_SETPIXEL, "gdi32!SetPixel"),
    (TH_GETPIXEL, "gdi32!GetPixel"),
    (TH_TEXTOUTA, "gdi32!TextOutA"),
    (TH_SETCOLOR, "gdi32!SetTextColor"),
    (TH_SETBKCOLOR, "gdi32!SetBkColor"),
    (TH_GETSTOCKOBJECT, "gdi32!GetStockObject"),
    (TH_CREATESOLIDBRUSH, "gdi32!CreateSolidBrush"),
    (TH_CREATECOMPATIBLEBITMAP, "gdi32!CreateCompatibleBitmap"),
    (TH_GETOBJECTA, "gdi32!GetObjectA"),
    (TH_SETSTRETCHBLTMODE, "gdi32!SetStretchBltMode"),
    (TH_GETDEVICECAPS, "gdi32!GetDeviceCaps"),
    (TH_DDRAWCREATE, "ddraw!DirectDrawCreate"),
    (TH_DDRAWCREATEEX, "ddraw!DirectDrawCreateEx"),
    (TH_DDRAWENUMERATEA, "ddraw!DirectDrawEnumerateA"),
    (TH_DDRAWENUMERATEEXA, "ddraw!DirectDrawEnumerateExA"),
    (TH_DIRECT3DCREATE9, "d3d9!Direct3DCreate9"),
    (TH_DIRECTSOUNDCREATE8, "dsound!DirectSoundCreate8"),
    (TH_DIRECTSOUNDCREATE8, "dsound!DirectSoundCreate"),
    (TH_DIRECTSOUNDENUMERATEA, "dsound!DirectSoundEnumerateA"),
    (TH_DIRECTSOUNDENUMERATEA, "dsound!DirectSoundEnumerateW"),
    (TH_XAUDIO2CREATE, "xaudio2_7!XAudio2Create"),
    (TH_XAUDIO2CREATE, "xaudio2_8!XAudio2Create"),
    (TH_XAUDIO2CREATE, "xaudio2_9!XAudio2Create"),
    (TH_WAVEOUTOPEN, "winmm!waveOutOpen"),
    (TH_WAVEOUTCLOSE, "winmm!waveOutClose"),
    (TH_WAVEOUTPREPARE, "winmm!waveOutPrepareHeader"),
    (TH_WAVEOUTUNPREPARE, "winmm!waveOutUnprepareHeader"),
    (TH_WAVEOUTWRITE, "winmm!waveOutWrite"),
    (TH_WAVEOUTRESET, "winmm!waveOutReset"),
    (TH_WAVEOUTGETPOSITION, "winmm!waveOutGetPosition"),
    (TH_WAVEOUTGETNUMDEVS, "winmm!waveOutGetNumDevs"),
    (TH_PLAYSOUNDA, "winmm!PlaySoundA"),
    (TH_PLAYSOUNDA, "winmm!PlaySoundW"),
    (TH_TIMEGETTIME, "winmm!timeGetTime"),
    (TH_WAVEOUTSETVOLUME, "winmm!waveOutSetVolume"),
    (TH_GETKEYSTATE, "user32!GetKeyState"),
    (TH_GETKEYBOARDSTATE, "user32!GetKeyboardState"),
    (TH_GETCURSORPOS, "user32!GetCursorPos"),
    (TH_SETCURSORPOS, "user32!SetCursorPos"),
    (TH_CLIPCURSOR, "user32!ClipCursor"),
    (TH_GETCLIPCURSOR, "user32!GetClipCursor"),
    (TH_MAPVIRTUALKEYA, "user32!MapVirtualKeyA"),
    (TH_MAPVIRTUALKEYW, "user32!MapVirtualKeyW"),
    (TH_SETCAPTURE, "user32!SetCapture"),
    (TH_RELEASECAPTURE, "user32!ReleaseCapture"),
    (TH_GETCAPTURE, "user32!GetCapture"),
    (TH_GETDOUBLECLICKTIME, "user32!GetDoubleClickTime"),
    (TH_VKKEYSCANA, "user32!VkKeyScanA"),
    (TH_GETKEYBOARDLAYOUT, "user32!GetKeyboardLayout"),
    (TH_REGISTERRAWINPUTDEVICES, "user32!RegisterRawInputDevices"),
    (TH_GETRAWINPUTDATA, "user32!GetRawInputData"),
    (TH_DIRECTINPUT8CREATE, "dinput8!DirectInput8Create"),
    (TH_XINPUTGETSTATE, "xinput1_3!XInputGetState"),
    (TH_XINPUTGETSTATE, "xinput1_4!XInputGetState"),
    (TH_XINPUTGETSTATE, "xinput9_1_0!XInputGetState"),
    (TH_XINPUTGETSTATE, "xinput1_1!XInputGetState"),
    (TH_XINPUTSETSTATE, "xinput1_3!XInputSetState"),
    (TH_XINPUTSETSTATE, "xinput1_4!XInputSetState"),
    (TH_XINPUTSETSTATE, "xinput9_1_0!XInputSetState"),
    (TH_XINPUTGETCAPABILITIES, "xinput1_3!XInputGetCapabilities"),
    (TH_XINPUTGETCAPABILITIES, "xinput1_4!XInputGetCapabilities"),
    (TH_XINPUTGETCAPABILITIES, "xinput9_1_0!XInputGetCapabilities"),
    (TH_XINPUTENABLE, "xinput1_3!XInputEnable"),
    (TH_XINPUTENABLE, "xinput1_4!XInputEnable"),
];

/// Register all built-in thunks on the CPU so direct calls work.
pub fn register_builtins(cpu: &mut Cpu) {
    for &(id, name) in BUILTINS {
        cpu.thunks.insert(THUNK_BASE + id as u64 * THUNK_STRIDE, id);
        cpu.thunks.insert(THUNK_BASE32 + id as u64 * THUNK_STRIDE, id);
        cpu.thunk_labels.insert(id, name.to_string());
    }
}

/// Read Win32 argument `n` using the guest's calling convention.
/// x64: RCX/RDX/R8/R9. x86 (stdcall): stack above the return address.
pub(crate) fn arg(cpu: &Cpu, n: u64) -> u64 {
    if cpu.mode == 32 {
        cpu.mem.r32(cpu.r[crate::cpu::RSP].wrapping_add(4 + n * 4)) as u64
    } else {
        match n {
            0 => cpu.r[RCX], 1 => cpu.r[RDX], 2 => cpu.r[8], 3 => cpu.r[9],
            // x64: args 5+ live on the stack above the 32-byte shadow space and
            // the pushed return address: [RSP + 8 (ret) + 32 (shadow) + (n-4)*8].
            _ => cpu.mem.r64(cpu.r[crate::cpu::RSP].wrapping_add(40 + (n - 4) * 8)),
        }
    }
}

/// Number of stack arguments a stdcall API cleans up itself (x86 only).
pub fn stdcall_nargs(id: u32) -> u64 {
    match id {
        TH_WRITEFILE => 5,
        TH_EXITPROCESS => 1,
        TH_GETLASTERROR => 0,
        TH_SETLASTERROR => 1,
        TH_GETSTDHANDLE => 1,
        TH_VIRTUALALLOC => 4,
        TH_VIRTUALFREE => 3,
        TH_GETMODULEHANDLEA | TH_GETMODULEHANDLEW => 1,
        TH_GETPROCESSHEAP => 0,
        TH_HEAPALLOC => 3,
        TH_HEAPFREE => 3,
        TH_QUERYPERFCOUNTER => 1,
        TH_QUERYPERFFREQ => 1,
        TH_GETTICKCOUNT64 => 0,
        TH_GETTICKCOUNT => 0,
        TH_SLEEP => 1,
        TH_GETASYNCKEYSTATE => 1,
        TH_DISP_INIT => 2,
        TH_DISP_PRESENT => 1,
        TH_DISP_KEYS => 0,
        TH_CREATEFILEA | TH_CREATEFILEW => 7,
        TH_READFILE => 5,
        TH_SETFILEPOINTER => 4,
        TH_GETFILESIZE => 2,
        TH_CLOSEHANDLE => 1,
        TH_FLUSHFILEBUFFERS => 1,
        TH_GETSYSTEMINFO => 1,
        TH_GETVERSIONEXA => 1,
        TH_ISPROCESSORFEATUREPRESENT => 1,
        TH_GETCURRENTPROCESSID => 0,
        TH_GETCURRENTTHREADID => 0,
        TH_ISDEBUGGERPRESENT => 0,
        TH_SETUNHANDLEDEXCEPTIONFILTER => 1,
        TH_OUTPUTDEBUGSTRINGA => 1,
        TH_GETSYSTEMTIMEASFILETIME => 1,
        TH_GETMODULEFILENAMEA => 3,
        TH_GETCOMMANDLINEA => 0,
        TH_VIRTUALPROTECT => 4,
        TH_GETCURRENTPROCESS => 0,
        TH_GETCURRENTTHREAD => 0,
        TH_THREAD_EXIT | TH_CALLBACK_RETURN => 0,
        TH_CREATETHREAD => 6,
        TH_EXITTHREAD => 1,
        TH_RESUMETHREAD | TH_SUSPENDTHREAD => 1,
        TH_SWITCHTOTHREAD => 0,
        TH_SLEEPEX => 2,
        TH_WAITFORSINGLEOBJECT => 2,
        TH_WAITFORSINGLEOBJECTEX => 3,
        TH_WAITFORMULTIPLEOBJECTS => 4,
        TH_CREATEEVENTA | TH_CREATEEVENTW => 4,
        TH_SETEVENT | TH_RESETEVENT | TH_PULSEEVENT => 1,
        TH_CREATEMUTEXA | TH_CREATEMUTEXW => 3,
        TH_RELEASEMUTEX => 1,
        TH_CREATESEMAPHOREA | TH_CREATESEMAPHOREW => 4,
        TH_RELEASESEMAPHORE => 3,
        TH_INITCRITICALSECTION => 1,
        TH_INITCRITICALSECTIONANDSPINCOUNT => 2,
        TH_ENTERCRITICALSECTION | TH_LEAVECRITICALSECTION
        | TH_DELETECRITICALSECTION | TH_TRYENTERCRITICALSECTION => 1,
        TH_TLSALLOC => 0,
        TH_TLSFREE | TH_TLSGETVALUE => 1,
        TH_TLSSETVALUE => 2,
        TH_INTERLOCKEDINCREMENT | TH_INTERLOCKEDDECREMENT => 1,
        TH_INTERLOCKEDEXCHANGE | TH_INTERLOCKEDEXCHANGEADD => 2,
        TH_INTERLOCKEDCOMPAREEXCHANGE => 3,
        TH_GETEXITCODETHREAD => 2,
        TH_RAISEEXCEPTION | TH_RTLUNWIND => 4,
        TH_REGISTERCLASSEXA | TH_REGISTERCLASSEXW => 1,
        TH_CREATEWINDOWEXA | TH_CREATEWINDOWEXW => 12,
        TH_DEFWINDOWPROCA | TH_DEFWINDOWPROCW => 4,
        TH_DESTROYWINDOW => 1,
        TH_SHOWWINDOW => 2,
        TH_UPDATEWINDOW => 1,
        TH_GETMESSAGEA | TH_GETMESSAGEW => 4,
        TH_PEEKMESSAGEA | TH_PEEKMESSAGEW => 5,
        TH_TRANSLATEMESSAGE => 1,
        TH_DISPATCHMESSAGEA | TH_DISPATCHMESSAGEW => 1,
        TH_POSTQUITMESSAGE => 1,
        TH_POSTMESSAGEA | TH_SENDMESSAGEA => 4,
        TH_GETCLIENTRECT | TH_GETWINDOWRECT => 2,
        TH_SETWINDOWPOS => 7,
        TH_MOVEWINDOW => 6,
        TH_GETSYSTEMMETRICS => 1,
        TH_SETWINDOWLONGA => 3,
        TH_GETWINDOWLONGA => 2,
        TH_SETWINDOWTEXTA => 2,
        TH_GETWINDOWTEXTA => 3,
        TH_LOADCURSORA | TH_LOADICONA => 2,
        TH_SETCURSOR | TH_SHOWCURSOR => 1,
        TH_MESSAGEBOXA => 4,
        TH_INVALIDATERECT => 3,
        TH_BEGINPAINT | TH_ENDPAINT => 2,
        TH_GETDC => 1,
        TH_RELEASEDC => 2,
        TH_ADJUSTWINDOWRECT => 3,
        TH_CLIENTTOSCREEN | TH_SCREENTOCLIENT => 2,
        TH_SETFOREGROUNDWINDOW | TH_SETFOCUS => 1,
        TH_GETFOREGROUNDWINDOW => 0,
        TH_CHANGEDISPLAYSETTINGSA => 2,
        TH_ENUMDISPLAYSETTINGSA => 3,
        TH_CREATECOMPATIBLEDC => 1,
        TH_CREATEDIBSECTION => 6,
        TH_SELECTOBJECT => 2,
        TH_DELETEOBJECT => 1,
        TH_DELETEDC => 1,
        TH_BITBLT => 9,
        TH_STRETCHBLT => 11,
        TH_PATBLT => 6,
        TH_SETPIXEL => 4,
        TH_GETPIXEL => 3,
        TH_TEXTOUTA => 5,
        TH_SETCOLOR => 2,
        TH_SETBKCOLOR => 2,
        TH_GETSTOCKOBJECT => 1,
        TH_CREATESOLIDBRUSH => 1,
        TH_CREATECOMPATIBLEBITMAP => 3,
        TH_GETOBJECTA => 3,
        TH_SETSTRETCHBLTMODE => 2,
        TH_GETDEVICECAPS => 2,
        TH_DDRAWCREATE => 3,
        TH_DDRAWCREATEEX => 4,
        TH_DDRAWENUMERATEA => 2,
        TH_DDRAWENUMERATEEXA => 3,
        TH_DIRECT3DCREATE9 => 1,
        TH_DIRECTSOUNDCREATE8 => 3,
        TH_DIRECTSOUNDENUMERATEA => 2,
        TH_XAUDIO2CREATE => 3,
        TH_WAVEOUTOPEN => 6,
        TH_WAVEOUTCLOSE => 1,
        TH_WAVEOUTPREPARE | TH_WAVEOUTUNPREPARE | TH_WAVEOUTWRITE => 3,
        TH_WAVEOUTRESET => 1,
        TH_WAVEOUTGETPOSITION => 3,
        TH_WAVEOUTGETNUMDEVS => 0,
        TH_PLAYSOUNDA => 3,
        TH_TIMEGETTIME => 0,
        TH_WAVEOUTSETVOLUME => 2,
        TH_GETKEYSTATE => 1,
        TH_GETKEYBOARDSTATE => 1,
        TH_GETCURSORPOS => 1,
        TH_SETCURSORPOS => 2,
        TH_CLIPCURSOR => 1,
        TH_GETCLIPCURSOR => 1,
        TH_MAPVIRTUALKEYA | TH_MAPVIRTUALKEYW => 2,
        TH_SETCAPTURE => 1,
        TH_RELEASECAPTURE => 0,
        TH_GETCAPTURE => 0,
        TH_GETDOUBLECLICKTIME => 0,
        TH_VKKEYSCANA => 1,
        TH_GETKEYBOARDLAYOUT => 1,
        TH_REGISTERRAWINPUTDEVICES => 3,
        TH_GETRAWINPUTDATA => 5,
        TH_DIRECTINPUT8CREATE => 5,
        TH_XINPUTGETSTATE => 2,
        TH_XINPUTSETSTATE => 2,
        TH_XINPUTGETCAPABILITIES => 3,
        TH_XINPUTENABLE => 1,
        id if id >= crate::input::COMI_BASE && id < crate::input::COMI_BASE + 200 => crate::input::comi_nargs(id),
        id if id >= crate::audio::COMA_BASE && id < crate::audio::COMA_BASE + 700 => crate::audio::coma_nargs(id),
        id if id >= crate::ddraw::COM_BASE && id < crate::ddraw::COM_BASE + 600 => crate::ddraw::com_nargs(id),
        id if id >= crate::d3d9::COM9_BASE && id < crate::d3d9::COM9_BASE + 1400 => crate::d3d9::com9_nargs(id),
        _ => 0,
    }
}

pub(crate) fn builtin_id(func: &str) -> Option<u32> {
    Some(match func {
        "WriteFile" => TH_WRITEFILE,
        "ExitProcess" => TH_EXITPROCESS,
        "GetLastError" => TH_GETLASTERROR,
        "SetLastError" => TH_SETLASTERROR,
        "GetStdHandle" => TH_GETSTDHANDLE,
        "VirtualAlloc" => TH_VIRTUALALLOC,
        "VirtualFree" => TH_VIRTUALFREE,
        "GetModuleHandleA" => TH_GETMODULEHANDLEA,
        "GetModuleHandleW" => TH_GETMODULEHANDLEW,
        "LoadLibraryA" => TH_LOADLIBRARYA,
        "LoadLibraryW" => TH_LOADLIBRARYW,
        "LoadLibraryExA" => TH_LOADLIBRARYEXA,
        "LoadLibraryExW" => TH_LOADLIBRARYEXW,
        "GetProcAddress" => TH_GETPROCADDRESS,
        "FreeLibrary" => TH_FREELIBRARY,
        "GetModuleHandleExA" => TH_GETMODULEHANDLEEXA,
        "GetModuleHandleExW" => TH_GETMODULEHANDLEEXW,
        "GetModuleFileNameA" => TH_GETMODULEFILENAMEA,
        "GetModuleFileNameW" => TH_GETMODULEFILENAMEW,
        "DisableThreadLibraryCalls" => TH_DISABLETHREADLIBRARYCALLS,
        "GetProcessHeap" => TH_GETPROCESSHEAP,
        "HeapAlloc" => TH_HEAPALLOC,
        "HeapFree" => TH_HEAPFREE,
        "QueryPerformanceCounter" => TH_QUERYPERFCOUNTER,
        "QueryPerformanceFrequency" => TH_QUERYPERFFREQ,
        "GetTickCount64" => TH_GETTICKCOUNT64,
        "GetTickCount" => TH_GETTICKCOUNT,
        "Sleep" => TH_SLEEP,
        "GetAsyncKeyState" => TH_GETASYNCKEYSTATE,
        "SimorghInit" => TH_DISP_INIT,
        "SimorghPresent" => TH_DISP_PRESENT,
        "SimorghGetKeys" => TH_DISP_KEYS,
        "CreateFileA" => TH_CREATEFILEA,
        "CreateFileW" => TH_CREATEFILEW,
        "ReadFile" => TH_READFILE,
        "SetFilePointer" => TH_SETFILEPOINTER,
        "GetFileSize" => TH_GETFILESIZE,
        "CloseHandle" => TH_CLOSEHANDLE,
        "FlushFileBuffers" => TH_FLUSHFILEBUFFERS,
        "GetSystemInfo" => TH_GETSYSTEMINFO,
        "GetVersionExA" => TH_GETVERSIONEXA,
        "IsProcessorFeaturePresent" => TH_ISPROCESSORFEATUREPRESENT,
        "GetCurrentProcessId" => TH_GETCURRENTPROCESSID,
        "GetCurrentThreadId" => TH_GETCURRENTTHREADID,
        "IsDebuggerPresent" => TH_ISDEBUGGERPRESENT,
        "SetUnhandledExceptionFilter" => TH_SETUNHANDLEDEXCEPTIONFILTER,
        "OutputDebugStringA" => TH_OUTPUTDEBUGSTRINGA,
        "GetSystemTimeAsFileTime" => TH_GETSYSTEMTIMEASFILETIME,
        "GetModuleFileNameA" => TH_GETMODULEFILENAMEA,
        "GetCommandLineA" => TH_GETCOMMANDLINEA,
        "VirtualProtect" => TH_VIRTUALPROTECT,
        "GetCurrentProcess" => TH_GETCURRENTPROCESS,
        "GetCurrentThread" => TH_GETCURRENTTHREAD,
        // Everything else resolves straight from the BUILTINS table.
        _ => {
            for &(id, name) in BUILTINS {
                if let Some(pos) = name.find('!') {
                    if &name[pos + 1..] == func { return Some(id); }
                }
            }
            return None;
        }
    })
}

/// Resolve a PE's import table against the built-in API set and patch the IAT.
/// Unknown imports get a stub thunk that warns once and returns 0, so the
/// program degrades gracefully instead of crashing on an unmapped address.
/// Returns the list of unresolved "dll!function" names.
pub fn resolve_imports(cpu: &mut Cpu, pe: &PeFile) -> Vec<String> {
    resolve_imports_at(cpu, pe, pe.image_base)
}

/// Create a stub thunk (logs "unresolved" and returns 0) for an import we
/// cannot satisfy yet. Returns its address. Shared by the loader.
pub fn make_stub_thunk(cpu: &mut Cpu, label: &str) -> u64 {
    let id = cpu.next_stub;
    cpu.next_stub += 1;
    cpu.thunk_labels.insert(id, label.to_string());
    let base = if cpu.mode == 32 { THUNK_BASE32 } else { THUNK_BASE };
    let addr = base + id as u64 * THUNK_STRIDE;
    cpu.thunks.insert(addr, id);
    addr
}

/// Fill a module's IAT at `base`. Imports resolve to (1) a loaded guest DLL
/// export, (2) a built-in thunk, or (3) a logged stub. Returns unresolved names.
pub fn resolve_imports_at(cpu: &mut Cpu, pe: &PeFile, base: u64) -> Vec<String> {
    let ptr_size: u64 = if pe.arch.bits() == 64 { 8 } else { 4 };
    let mut unresolved = Vec::new();
    for imp in &pe.imports {
        for (i, func) in imp.functions.iter().enumerate() {
            let addr = match cpu.resolve_import_addr(&imp.dll, func) {
                Some(a) => a,
                None => {
                    let label = format!("{}!{}", imp.dll, func);
                    unresolved.push(label.clone());
                    make_stub_thunk(cpu, &label)
                }
            };
            let slot = base + imp.iat_rva as u64 + i as u64 * ptr_size;
            cpu.mem.write_sz(slot, ptr_size as u8, addr);
        }
    }
    unresolved
}

/// Bump allocator shared by VirtualAlloc / HeapAlloc / syscall-alloc.
/// Pages are fresh (zeroed) and never reused, which matches HEAP_ZERO_MEMORY
/// semantics and keeps the model simple and safe.
fn alloc(cpu: &mut Cpu, size: u64) -> u64 {
    let rounded = (size + PAGE - 1) & !(PAGE - 1);
    let ptr = cpu.alloc_brk;
    cpu.mem.map(ptr, rounded.max(PAGE));
    cpu.alloc_brk = ptr.wrapping_add(rounded.max(PAGE));
    ptr
}

fn emit(cpu: &mut Cpu, data: &[u8]) {
    cpu.output.extend_from_slice(data);
    if cpu.echo_stdout {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(data);
        let _ = out.flush();
    }
}

/// Read a NUL-terminated guest string (ANSI if `wide` is false, UTF-16 else).
pub(crate) fn read_guest_str(cpu: &Cpu, ptr: u64, wide: bool) -> String {
    if ptr == 0 { return String::new(); }
    if wide {
        let mut out: Vec<u16> = Vec::new();
        let mut a = ptr;
        for _ in 0..4096 {
            let c = cpu.mem.r16(a);
            if c == 0 { break; }
            out.push(c); a = a.wrapping_add(2);
        }
        String::from_utf16_lossy(&out)
    } else {
        let mut out: Vec<u8> = Vec::new();
        let mut a = ptr;
        for _ in 0..4096 {
            let c = cpu.mem.r8(a);
            if c == 0 { break; }
            out.push(c); a = a.wrapping_add(1);
        }
        String::from_utf8_lossy(&out).to_string()
    }
}

/// Map a Windows guest path to a host path. Backslashes become '/'.
/// Drive `Z:` maps to the host root (Wine convention); any other drive is
/// stripped and the remainder stays relative to the working directory, so
/// game assets can be laid out under the CWD like a lightweight prefix.
pub(crate) fn map_guest_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        let drive = s.as_bytes()[0];
        s = s[2..].to_string();
        if drive == b'Z' || drive == b'z' { return s; }
    }
    while s.starts_with('/') { s.remove(0); }
    s
}

/// Execute a Win32 thunk. Returns the value placed in RAX.
/// Arguments are read via `arg`, which honors x64 register vs x86 stdcall
/// stack conventions transparently.
pub fn dispatch_thunk(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_WRITEFILE => {
            // handle, buf, len, lpNumberOfBytesWritten, lpOverlapped
            let handle = arg(cpu, 0);
            let buf = arg(cpu, 1);
            let len = arg(cpu, 2);
            let written = arg(cpu, 3);
            let data = cpu.mem.read(buf, len as usize);
            let n = if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Write;
                f.write(&data).unwrap_or(0)
            } else {
                emit(cpu, &data); data.len()
            };
            if written != 0 { cpu.mem.w32(written, n as u32); }
            1
        }
        TH_EXITPROCESS => {
            cpu.exit_code = Some(arg(cpu, 0) as u32);
            cpu.halted = true;
            0
        }
        TH_GETLASTERROR => cpu.last_error as u64,
        TH_SETLASTERROR => {
            cpu.last_error = arg(cpu, 0) as u32;
            0
        }
        TH_GETSTDHANDLE => {
            // DWORD nStdHandle (-10/-11/-12) → sign-extended pseudo-handle
            crate::cpu::sext(arg(cpu, 0) & 0xFFFF_FFFF, 4)
        }
        TH_VIRTUALALLOC => {
            let addr = arg(cpu, 0);
            let size = arg(cpu, 1);
            if addr == 0 {
                alloc(cpu, size)
            } else {
                cpu.mem.map(addr, (size + PAGE - 1) & !(PAGE - 1));
                addr
            }
        }
        TH_VIRTUALFREE => 1,
        TH_GETMODULEHANDLEA | TH_GETMODULEHANDLEW => {
            let p = arg(cpu, 0);
            if p == 0 { return cpu.image_base; }
            let name = read_guest_str(cpu, p, id == TH_GETMODULEHANDLEW);
            cpu.get_module_handle(&name)
        }
        TH_LOADLIBRARYA | TH_LOADLIBRARYW | TH_LOADLIBRARYEXA | TH_LOADLIBRARYEXW => {
            let wide = id == TH_LOADLIBRARYW || id == TH_LOADLIBRARYEXW;
            let name = read_guest_str(cpu, arg(cpu, 0), wide);
            cpu.load_library(&name)
        }
        TH_GETPROCADDRESS => {
            let hmod = arg(cpu, 0);
            let p = arg(cpu, 1);
            // Low values are ordinals (MAKEINTRESOURCE), not string pointers.
            let proc = if p < 0x10000 { format!("#{p}") } else { read_guest_str(cpu, p, false) };
            cpu.get_proc_address(hmod, &proc)
        }
        TH_FREELIBRARY => {
            if cpu.free_library(arg(cpu, 0)) { 1 } else { 0 }
        }
        TH_GETMODULEHANDLEEXA | TH_GETMODULEHANDLEEXW => {
            let flags = arg(cpu, 0);
            let p = arg(cpu, 1);
            let out = arg(cpu, 2);
            let h = if flags & 0x4 != 0 && p != 0 {
                // FROM_ADDRESS: find the module containing p.
                match cpu.modules.iter().find(|m| p >= m.base && p < m.base + m.size) {
                    Some(m) => m.base, None => 0,
                }
            } else if p == 0 { cpu.image_base } else {
                let name = read_guest_str(cpu, p, id == TH_GETMODULEHANDLEEXW);
                cpu.get_module_handle(&name)
            };
            if h == 0 { cpu.last_error = 126; return 0; }
            if out != 0 {
                if cpu.mode == 32 { cpu.mem.w32(out, h as u32); } else { cpu.mem.w64(out, h); }
            }
            if flags & 0x2 == 0 { // refcount++ unless UNCHANGED_REFCOUNT
                if let Some(idx) = cpu.module_by_base(h) { cpu.modules[idx].refcount += 1; }
            }
            1
        }
        TH_GETMODULEFILENAMEA | TH_GETMODULEFILENAMEW => {
            let hmod = arg(cpu, 0);
            let buf = arg(cpu, 1);
            let cap = arg(cpu, 2) as usize;
            let name = if hmod == 0 || hmod == cpu.image_base {
                cpu.exe_path.clone()
            } else if let Some(idx) = cpu.module_by_base(hmod) {
                cpu.modules[idx].name.clone()
            } else { String::new() };
            if name.is_empty() || buf == 0 || cap == 0 { cpu.last_error = 126; return 0; }
            let wide = id == TH_GETMODULEFILENAMEW;
            let mut n = 0usize;
            if wide {
                for u in name.encode_utf16() {
                    if n + 1 >= cap { break; }
                    cpu.mem.w16(buf + n as u64 * 2, u); n += 1;
                }
                cpu.mem.w16(buf + n as u64 * 2, 0);
            } else {
                for b in name.bytes() {
                    if n + 1 >= cap { break; }
                    cpu.mem.w8(buf + n as u64, b); n += 1;
                }
                cpu.mem.w8(buf + n as u64, 0);
            }
            n as u64
        }
        TH_DISABLETHREADLIBRARYCALLS => 1,
        TH_GETPROCESSHEAP => FAKE_HEAP,
        TH_HEAPALLOC => alloc(cpu, arg(cpu, 2)),
        TH_HEAPFREE => 1,
        TH_QUERYPERFCOUNTER => {
            let ptr = arg(cpu, 0);
            let ns = cpu.start.elapsed().as_nanos() as u64;
            if ptr != 0 { cpu.mem.w64(ptr, ns); }
            1
        }
        TH_QUERYPERFFREQ => {
            let ptr = arg(cpu, 0);
            if ptr != 0 { cpu.mem.w64(ptr, 1_000_000_000); } // nanosecond resolution
            1
        }
        TH_GETTICKCOUNT64 => cpu.start.elapsed().as_millis() as u64,
        TH_GETTICKCOUNT => cpu.start.elapsed().as_millis() as u32 as u64,
        TH_SLEEP | TH_SLEEPEX => {
            let ms = arg(cpu, 0) as u32;
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            if ms == 0 {
                cpu.threads[i].state = ThreadState::Ready; // yield quantum
            } else if cpu.in_callback == 0 {
                let deadline = if ms == INFINITE { u64::MAX }
                               else { now_ns().wrapping_add(ms as u64 * 1_000_000) };
                cpu.threads[i].wait = WaitKind::Sleep { deadline };
                cpu.threads[i].state = ThreadState::Blocked;
            } else {
                // Inside a guest callback we cannot context-switch; approximate.
                std::thread::sleep(std::time::Duration::from_millis(ms.min(10) as u64));
            }
            0
        }
        TH_GETASYNCKEYSTATE => {
            crate::input::refresh(cpu);
            let vk = (arg(cpu, 0) & 0xFF) as usize;
            if cpu.input.vk[vk] & 0x80 != 0 { 0x8000 } else { 0 }
        }
        TH_DISP_INIT => {
            let (w, h) = (arg(cpu, 0) as u32, arg(cpu, 1) as u32);
            if let Some(d) = &cpu.display { d.lock().unwrap().init(w, h); }
            0
        }
        TH_DISP_PRESENT => {
            crate::audio::tick(cpu);
            let ptr = arg(cpu, 0);
            if let Some(d) = &cpu.display {
                let (w, h) = { let s = d.lock().unwrap(); (s.width, s.height) };
                let n = (w as usize) * (h as usize) * 4;
                if n > 0 {
                    let pixels = cpu.mem.read(ptr, n);
                    d.lock().unwrap().present(&pixels);
                }
            }
            1
        }
        TH_DISP_KEYS => cpu.display.as_ref().map(|d| d.lock().unwrap().keys as u64).unwrap_or(0),
        TH_CREATEFILEA | TH_CREATEFILEW => {
            let path = read_guest_str(cpu, arg(cpu, 0), id == TH_CREATEFILEW);
            let access = arg(cpu, 1);
            let disposition = arg(cpu, 4);
            let host = map_guest_path(&path);
            let mut opts = std::fs::OpenOptions::new();
            let rd = access & 0x8000_0000 != 0;
            let wr = access & 0x4000_0000 != 0;
            opts.read(rd).write(wr);
            match disposition {
                1 => { opts.write(true).create_new(true); }          // CREATE_NEW
                2 => { opts.write(true).create(true).truncate(true); } // CREATE_ALWAYS
                4 => { opts.write(true).create(true); }              // OPEN_ALWAYS
                5 => { opts.write(true).truncate(true); }            // TRUNCATE_EXISTING
                _ => {}                                              // OPEN_EXISTING
            }
            if !rd && !wr { opts.read(true); }
            match opts.open(&host) {
                Ok(f) => { let h = cpu.next_handle; cpu.next_handle += 1; cpu.files.insert(h, f); cpu.last_error = 0; h }
                Err(_) => { cpu.last_error = 2; u64::MAX }           // INVALID_HANDLE_VALUE
            }
        }
        TH_READFILE => {
            let handle = arg(cpu, 0);
            let buf = arg(cpu, 1);
            let len = arg(cpu, 2) as usize;
            let out = arg(cpu, 3);
            if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Read;
                let mut tmp = vec![0u8; len];
                match f.read(&mut tmp) {
                    Ok(n) => { cpu.mem.write(buf, &tmp[..n]); if out != 0 { cpu.mem.w32(out, n as u32); } 1 }
                    Err(_) => { if out != 0 { cpu.mem.w32(out, 0); } cpu.last_error = 5; 0 }
                }
            } else { if out != 0 { cpu.mem.w32(out, 0); } cpu.last_error = 6; 0 }
        }
        TH_SETFILEPOINTER => {
            let handle = arg(cpu, 0);
            let lo = arg(cpu, 1) as u32 as i32 as i64;
            let hi_ptr = arg(cpu, 2);
            let method = arg(cpu, 3);
            let hi = if hi_ptr != 0 { cpu.mem.r32(hi_ptr) as i32 as i64 } else { 0 };
            let dist = (hi << 32) | (lo as u32 as i64);
            if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Seek;
                let whence = match method {
                    1 => std::io::SeekFrom::Current(dist),
                    2 => std::io::SeekFrom::End(dist),
                    _ => std::io::SeekFrom::Start(dist.max(0) as u64),
                };
                match f.seek(whence) {
                    Ok(p) => { if hi_ptr != 0 { cpu.mem.w32(hi_ptr, (p >> 32) as u32); } p as u32 as u64 }
                    Err(_) => { cpu.last_error = 87; u64::MAX }
                }
            } else { cpu.last_error = 6; u64::MAX }
        }
        TH_GETFILESIZE => {
            let handle = arg(cpu, 0);
            let hi_ptr = arg(cpu, 1);
            if let Some(f) = cpu.files.get(&handle) {
                match f.metadata() {
                    Ok(m) => { let sz = m.len(); if hi_ptr != 0 { cpu.mem.w32(hi_ptr, (sz >> 32) as u32); } sz as u32 as u64 }
                    Err(_) => u64::MAX,
                }
            } else { u64::MAX }
        }
        TH_CLOSEHANDLE => { let h = arg(cpu, 0); cpu.files.remove(&h); 1 }
        TH_FLUSHFILEBUFFERS => {
            let h = arg(cpu, 0);
            if let Some(f) = cpu.files.get_mut(&h) { use std::io::Write; let _ = f.flush(); }
            1
        }
        TH_GETSYSTEMINFO => {
            let p = arg(cpu, 0);
            if p != 0 {
                let arch: u16 = if cpu.mode == 32 { 0 } else { 9 };
                cpu.mem.w16(p, arch); cpu.mem.w16(p + 2, 0);
                cpu.mem.w32(p + 4, 4096);
                if cpu.mode == 32 {
                    cpu.mem.w32(p + 8, 0x1_0000); cpu.mem.w32(p + 12, 0x7FFE_FFFF);
                    cpu.mem.w32(p + 16, 0xFFFF); cpu.mem.w32(p + 20, 4);
                    cpu.mem.w32(p + 24, 586); cpu.mem.w32(p + 28, 65536);
                    cpu.mem.w16(p + 32, 6); cpu.mem.w16(p + 34, 0x0100);
                } else {
                    cpu.mem.w64(p + 8, 0x1_0000); cpu.mem.w64(p + 16, 0x7FFF_FFFE_FFFF);
                    cpu.mem.w64(p + 24, 0xFFFF); cpu.mem.w32(p + 32, 4);
                    cpu.mem.w32(p + 36, 8664); cpu.mem.w32(p + 40, 65536);
                    cpu.mem.w16(p + 44, 6); cpu.mem.w16(p + 46, 0x0100);
                }
            }
            0
        }
        TH_GETVERSIONEXA => {
            let p = arg(cpu, 0);
            if p != 0 {
                cpu.mem.w32(p + 4, 10); cpu.mem.w32(p + 8, 0);
                cpu.mem.w32(p + 12, 19041); cpu.mem.w32(p + 16, 2);
                cpu.mem.write(p + 20, &[0u8; 128]);
            }
            1
        }
        TH_ISPROCESSORFEATUREPRESENT => {
            // Report the common ISA features a game probes for as present.
            match arg(cpu, 0) { 6 | 10 | 12 | 13 | 14 | 15 | 17 | 20 | 23 | 25 => 1, _ => 0 }
        }
        TH_GETCURRENTPROCESSID => 1000,
        TH_GETCURRENTTHREADID => cpu.cur_tid() as u64,
        TH_GETCURRENTPROCESS => u64::MAX,       // pseudo-handle (current process)
        TH_GETCURRENTTHREAD => u64::MAX - 1,    // pseudo-handle (current thread)
        TH_ISDEBUGGERPRESENT => 0,
        TH_SETUNHANDLEDEXCEPTIONFILTER => { let prev = cpu.unhandled_filter; cpu.unhandled_filter = arg(cpu, 0); prev }
        TH_OUTPUTDEBUGSTRINGA => {
            let s = read_guest_str(cpu, arg(cpu, 0), false);
            let msg = format!("[debug] {s}");
            if !cpu.warnings.contains(&msg) { cpu.warnings.push(msg); }
            0
        }
        TH_GETSYSTEMTIMEASFILETIME => {
            let p = arg(cpu, 0);
            if p != 0 {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                let ft = (now.as_secs() + 11_644_473_600) * 10_000_000 + (now.subsec_nanos() as u64) / 100;
                cpu.mem.w64(p, ft);
            }
            0
        }
        TH_GETMODULEFILENAMEA => {
            let buf = arg(cpu, 1);
            let cap = arg(cpu, 2) as usize;
            let name = b"C:\\game\\game.exe";
            let n = name.len().min(cap.saturating_sub(1));
            if buf != 0 && cap > 0 { cpu.mem.write(buf, &name[..n]); cpu.mem.w8(buf + n as u64, 0); }
            n as u64
        }
        TH_GETCOMMANDLINEA => {
            if cpu.cmdline_ptr == 0 {
                let s = b"game.exe\0";
                let p = alloc(cpu, s.len() as u64);
                cpu.mem.write(p, s);
                cpu.cmdline_ptr = p;
            }
            cpu.cmdline_ptr
        }
        TH_VIRTUALPROTECT => {
            let old = arg(cpu, 3);
            if old != 0 { cpu.mem.w32(old, 0x40); } // PAGE_EXECUTE_READWRITE
            1
        }
        // ---- threads + synchronization ----
        TH_THREAD_EXIT => {
            // Reached via RET from a thread proc: exit with the proc's return value.
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            cpu.threads[i].exit_code = cpu.r[RAX] as u32;
            cpu.threads[i].state = ThreadState::Dead;
            0
        }
        TH_CALLBACK_RETURN => 0, // sentinel; call_guest breaks before executing it
        TH_CREATETHREAD => {
            let start = arg(cpu, 2);
            let param = arg(cpu, 3);
            let flags = arg(cpu, 4);
            let tid_ptr = arg(cpu, 5);
            let (h, tid) = cpu.spawn_thread(start, param, flags & 4 != 0);
            if tid_ptr != 0 { cpu.mem.w32(tid_ptr, tid); }
            h
        }
        TH_EXITTHREAD => {
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            cpu.threads[i].exit_code = arg(cpu, 0) as u32;
            cpu.threads[i].state = ThreadState::Dead;
            0
        }
        TH_RESUMETHREAD => { if cpu.resume_thread(arg(cpu, 0)) { 0 } else { u64::MAX } }
        TH_SUSPENDTHREAD => {
            let h = arg(cpu, 0);
            let tid = match cpu.sync_objs.get(&h) { Some(SyncObj::Thread { tid }) => *tid, _ => return u64::MAX };
            if let Some(i) = cpu.threads.iter().position(|t| t.tid == tid) {
                if cpu.threads[i].state != ThreadState::Dead {
                    cpu.threads[i].state = ThreadState::Suspended;
                }
                0
            } else { u64::MAX }
        }
        TH_SWITCHTOTHREAD => {
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            cpu.threads[i].state = ThreadState::Ready; // maybe_schedule picks next
            1
        }
        TH_WAITFORSINGLEOBJECT | TH_WAITFORSINGLEOBJECTEX => {
            let h = arg(cpu, 0);
            let timeout = arg(cpu, 1) as u32;
            let tid = cpu.cur_tid();
            let handles = vec![h];
            if let Some(res) = cpu.wait_try(&handles, false, tid) { return res; }
            if timeout == 0 { return WAIT_TIMEOUT; }
            if cpu.in_callback > 0 { return WAIT_TIMEOUT; } // cannot block in a callback
            cpu.block_on_objects(handles, false, timeout);
            0 // final result written into saved RAX on wake
        }
        TH_WAITFORMULTIPLEOBJECTS => {
            let count = arg(cpu, 0) as usize;
            let ptr = arg(cpu, 1);
            let all = arg(cpu, 2) != 0;
            let timeout = arg(cpu, 3) as u32;
            let mut handles = Vec::new();
            for i in 0..count.min(64) {
                let h = if cpu.mode == 32 { cpu.mem.r32(ptr + i as u64 * 4) as u64 }
                        else { cpu.mem.r64(ptr + i as u64 * 8) };
                handles.push(h);
            }
            let tid = cpu.cur_tid();
            if let Some(res) = cpu.wait_try(&handles, all, tid) { return res; }
            if timeout == 0 { return WAIT_TIMEOUT; }
            if cpu.in_callback > 0 { return WAIT_TIMEOUT; }
            cpu.block_on_objects(handles, all, timeout);
            0
        }
        TH_CREATEEVENTA | TH_CREATEEVENTW => {
            let manual = arg(cpu, 1) != 0;
            let initial = arg(cpu, 2) != 0;
            let h = cpu.next_handle; cpu.next_handle += 1;
            cpu.sync_objs.insert(h, SyncObj::Event { manual, signaled: initial });
            h
        }
        TH_SETEVENT => {
            if let Some(SyncObj::Event { signaled, .. }) = cpu.sync_objs.get_mut(&arg(cpu, 0)) {
                *signaled = true; 1
            } else { cpu.last_error = 6; 0 }
        }
        TH_RESETEVENT => {
            if let Some(SyncObj::Event { signaled, .. }) = cpu.sync_objs.get_mut(&arg(cpu, 0)) {
                *signaled = false; 1
            } else { cpu.last_error = 6; 0 }
        }
        TH_PULSEEVENT => {
            let h = arg(cpu, 0);
            if let Some(SyncObj::Event { signaled, .. }) = cpu.sync_objs.get_mut(&h) { *signaled = true; }
            // Wake anyone blocked on it right now, then reset (pulse semantics).
            let n = cpu.threads.len();
            for i in 0..n {
                if cpu.threads[i].state == ThreadState::Blocked {
                    let on_it = match cpu.threads[i].wait.clone() {
                        WaitKind::Objects { handles, .. } => handles.contains(&h),
                        _ => false,
                    };
                    if on_it { cpu.wake_thread_pub(i); }
                }
            }
            if let Some(SyncObj::Event { signaled, .. }) = cpu.sync_objs.get_mut(&h) { *signaled = false; }
            1
        }
        TH_CREATEMUTEXA | TH_CREATEMUTEXW => {
            let initial = arg(cpu, 1) != 0;
            let tid = if initial { cpu.cur_tid() } else { 0 };
            let h = cpu.next_handle; cpu.next_handle += 1;
            cpu.sync_objs.insert(h, SyncObj::Mutex { owner: tid, count: if initial { 1 } else { 0 } });
            h
        }
        TH_RELEASEMUTEX => {
            let h = arg(cpu, 0);
            let tid = cpu.cur_tid();
            let ok = match cpu.sync_objs.get_mut(&h) {
                Some(SyncObj::Mutex { owner, count }) if *owner == tid => {
                    *count -= 1; if *count == 0 { *owner = 0; } true
                }
                _ => false,
            };
            if ok { 1 } else { cpu.last_error = 287; 0 }
        }
        TH_CREATESEMAPHOREA | TH_CREATESEMAPHOREW => {
            let initial = arg(cpu, 1) as i32;
            let max = arg(cpu, 2) as i32;
            let h = cpu.next_handle; cpu.next_handle += 1;
            cpu.sync_objs.insert(h, SyncObj::Semaphore { count: initial, max });
            h
        }
        TH_RELEASESEMAPHORE => {
            let h = arg(cpu, 0);
            let rel = arg(cpu, 1) as i32;
            let prev_ptr = arg(cpu, 2);
            let ok = match cpu.sync_objs.get_mut(&h) {
                Some(SyncObj::Semaphore { count, max }) => {
                    let prev = *count;
                    if prev_ptr != 0 { cpu.mem.w32(prev_ptr, prev as u32); }
                    *count = (*count + rel).min(*max);
                    true
                }
                _ => false,
            };
            if ok { 1 } else { cpu.last_error = 6; 0 }
        }
        TH_INITCRITICALSECTION | TH_INITCRITICALSECTIONANDSPINCOUNT => {
            let addr = arg(cpu, 0);
            cpu.crit_secs.insert(addr, crate::sched::CritSec { owner: 0, recursion: 0 });
            // Zero the guest RTL_CRITICAL_SECTION so code inspecting it sees sane fields.
            for k in 0..6u64 { cpu.mem.w32(addr + k * 4, 0); }
            cpu.mem.w32(addr + 4, u32::MAX); // LockCount = -1 (unlocked)
            if id == TH_INITCRITICALSECTIONANDSPINCOUNT { 1 } else { 0 }
        }
        TH_ENTERCRITICALSECTION => {
            let addr = arg(cpu, 0);
            let tid = cpu.cur_tid();
            if !cpu.cs_try_acquire(addr, tid) && cpu.in_callback == 0 {
                let i = cpu.cur_thread;
                cpu.threads[i].wait = WaitKind::CritSec { addr };
                cpu.threads[i].state = ThreadState::Blocked;
            }
            0
        }
        TH_TRYENTERCRITICALSECTION => {
            let tid = cpu.cur_tid();
            if cpu.cs_try_acquire(arg(cpu, 0), tid) { 1 } else { 0 }
        }
        TH_LEAVECRITICALSECTION => {
            let tid = cpu.cur_tid();
            cpu.cs_release(arg(cpu, 0), tid);
            0
        }
        TH_DELETECRITICALSECTION => { cpu.crit_secs.remove(&arg(cpu, 0)); 0 }
        TH_TLSALLOC => {
            cpu.ensure_main_thread();
            let mut idx = 0u32;
            while idx < 64 {
                if cpu.tls_bitmap & (1u64 << idx) == 0 {
                    cpu.tls_bitmap |= 1u64 << idx;
                    return idx as u64;
                }
                idx += 1;
            }
            u64::MAX
        }
        TH_TLSFREE => { cpu.tls_bitmap &= !(1u64 << (arg(cpu, 0) & 63)); 1 }
        TH_TLSGETVALUE => { cpu.last_error = 0; cpu.tls_get(arg(cpu, 0) as u32) }
        TH_TLSSETVALUE => { cpu.tls_set(arg(cpu, 0) as u32, arg(cpu, 1)); 1 }
        TH_INTERLOCKEDINCREMENT => {
            let p = arg(cpu, 0);
            let v = (cpu.mem.r32(p) as i32).wrapping_add(1);
            cpu.mem.w32(p, v as u32); v as u32 as u64
        }
        TH_INTERLOCKEDDECREMENT => {
            let p = arg(cpu, 0);
            let v = (cpu.mem.r32(p) as i32).wrapping_sub(1);
            cpu.mem.w32(p, v as u32); v as u32 as u64
        }
        TH_INTERLOCKEDEXCHANGE => {
            let p = arg(cpu, 0); let v = arg(cpu, 1) as u32;
            let old = cpu.mem.r32(p); cpu.mem.w32(p, v); old as u64
        }
        TH_INTERLOCKEDCOMPAREEXCHANGE => {
            let p = arg(cpu, 0); let new = arg(cpu, 1) as u32; let expected = arg(cpu, 2) as u32;
            let old = cpu.mem.r32(p);
            if old == expected { cpu.mem.w32(p, new); }
            old as u64
        }
        TH_INTERLOCKEDEXCHANGEADD => {
            let p = arg(cpu, 0); let v = arg(cpu, 1) as u32;
            let old = cpu.mem.r32(p); cpu.mem.w32(p, old.wrapping_add(v)); old as u64
        }
        TH_GETEXITCODETHREAD => {
            let h = arg(cpu, 0); let ptr = arg(cpu, 1);
            match cpu.thread_exit_code(h) {
                Some(code) => { if ptr != 0 { cpu.mem.w32(ptr, code); } 1 }
                None => { cpu.last_error = 6; 0 }
            }
        }
        // ---- SEH (x86 FS:[0] chain) ----
        TH_RAISEEXCEPTION => {
            let code = arg(cpu, 0) as u32;
            let flags = arg(cpu, 1) as u32;
            let nargs = arg(cpu, 2) as u32;
            let args_ptr = arg(cpu, 3);
            crate::seh::raise(cpu, code, flags, nargs, args_ptr);
            0
        }
        TH_RTLUNWIND => {
            let target_frame = arg(cpu, 0);
            let target_ip = arg(cpu, 1);
            let rec = arg(cpu, 2);
            let ret_val = arg(cpu, 3);
            crate::seh::unwind(cpu, target_frame, target_ip, rec, ret_val);
            ret_val
        }
        // ---- Win32 windowing + message loop ----
        id if id >= TH_REGISTERCLASSEXA && id <= TH_ENUMDISPLAYSETTINGSA => {
            crate::window::dispatch(cpu, id)
        }
        // ---- GDI32 + DirectDraw/D3D7 (stage 4) ----
        id if id >= TH_CREATECOMPATIBLEDC && id <= TH_GETDEVICECAPS => crate::gdi::dispatch(cpu, id),
        TH_DDRAWCREATE => crate::ddraw::ddraw_create(cpu, false),
        TH_DDRAWCREATEEX => crate::ddraw::ddraw_create(cpu, true),
        TH_DDRAWENUMERATEA | TH_DDRAWENUMERATEEXA => crate::ddraw::ddraw_enumerate(cpu),
        TH_DIRECT3DCREATE9 => crate::d3d9::create_d3d9(cpu),
        TH_DIRECTSOUNDCREATE8 => crate::audio::create_dsound8(cpu),
        TH_DIRECTSOUNDENUMERATEA => crate::audio::create_dsound8(cpu),
        TH_XAUDIO2CREATE => crate::audio::xaudio2_create(cpu),
        TH_WAVEOUTOPEN => crate::audio::waveout_open(cpu),
        TH_WAVEOUTCLOSE => crate::audio::waveout_close(cpu),
        TH_WAVEOUTPREPARE => crate::audio::waveout_prepare(cpu),
        TH_WAVEOUTUNPREPARE => crate::audio::waveout_unprepare(cpu),
        TH_WAVEOUTWRITE => crate::audio::waveout_write(cpu),
        TH_WAVEOUTRESET => crate::audio::waveout_reset(cpu),
        TH_WAVEOUTGETPOSITION => crate::audio::waveout_getposition(cpu),
        TH_WAVEOUTGETNUMDEVS => crate::audio::waveout_getnumdevs(cpu),
        TH_PLAYSOUNDA => crate::audio::playsound(cpu),
        TH_TIMEGETTIME => crate::audio::timegettime(cpu),
        TH_WAVEOUTSETVOLUME => crate::audio::waveout_setvolume(cpu),
        TH_GETKEYSTATE => crate::input::getkeystate(cpu),
        TH_GETKEYBOARDSTATE => crate::input::getkeyboardstate(cpu),
        TH_GETCURSORPOS => crate::input::getcursorpos(cpu),
        TH_SETCURSORPOS => crate::input::setcursorpos(cpu),
        TH_CLIPCURSOR => crate::input::clipcursor(cpu),
        TH_GETCLIPCURSOR => crate::input::getclipcursor(cpu),
        TH_MAPVIRTUALKEYA | TH_MAPVIRTUALKEYW => crate::input::mapvirtualkey(cpu),
        TH_SETCAPTURE => crate::input::setcapture(cpu),
        TH_RELEASECAPTURE => crate::input::releasecapture(cpu),
        TH_GETCAPTURE => crate::input::getcapture(cpu),
        TH_GETDOUBLECLICKTIME => crate::input::getdoubleclicktime(cpu),
        TH_VKKEYSCANA => crate::input::vkkeyscan(cpu),
        TH_GETKEYBOARDLAYOUT => crate::input::getkeyboardlayout(cpu),
        TH_REGISTERRAWINPUTDEVICES => crate::input::registerrawinputdevices(cpu),
        TH_GETRAWINPUTDATA => crate::input::getrawinputdata(cpu),
        TH_DIRECTINPUT8CREATE => crate::input::create_dinput8(cpu),
        TH_XINPUTGETSTATE => crate::input::xinput_getstate(cpu),
        TH_XINPUTSETSTATE => crate::input::xinput_setstate(cpu),
        TH_XINPUTGETCAPABILITIES => crate::input::xinput_getcapabilities(cpu),
        TH_XINPUTENABLE => crate::input::xinput_enable(cpu),
        id if id >= crate::input::COMI_BASE && id < crate::input::COMI_BASE + 200 => crate::input::dispatch_comi(cpu, id),
        id if id >= crate::audio::COMA_BASE && id < crate::audio::COMA_BASE + 700 => crate::audio::dispatch_coma(cpu, id),
        id if id >= crate::ddraw::COM_BASE && id < crate::ddraw::COM_BASE + 600 => crate::ddraw::dispatch_com(cpu, id),
        id if id >= crate::d3d9::COM9_BASE && id < crate::d3d9::COM9_BASE + 1400 => crate::d3d9::dispatch_com9(cpu, id),
        _ => {
            // Unimplemented API stub: warn once, return 0 (graceful degradation).
            let label = cpu.thunk_labels.get(&id).cloned()
                .unwrap_or_else(|| format!("thunk#{id}"));
            let msg = format!("unimplemented Win32 API called: {label} (returned 0)");
            if !cpu.warnings.contains(&msg) {
                cpu.warnings.push(msg);
            }
            0
        }
    }
}

/// NT-style syscall bridge (SYSCALL instruction).
/// RAX = number; args RDI, RSI, RDX, R10, R8, R9.
///   1 = write(handle, buf, len)   2 = exit(code)   3 = alloc(size) -> ptr
pub fn syscall(cpu: &mut Cpu) -> Result<()> {
    let nr = cpu.r[RAX];
    match nr {
        1 => {
            let data = cpu.mem.read(cpu.r[RSI], cpu.r[RDX] as usize);
            emit(cpu, &data);
            cpu.r[RAX] = data.len() as u64;
        }
        2 => {
            cpu.exit_code = Some(cpu.r[RDI] as u32);
            cpu.halted = true;
        }
        3 => {
            let ptr = alloc(cpu, cpu.r[RDI]);
            cpu.r[RAX] = ptr;
        }
        _ => return Err(Error::Unsupported(format!("syscall {nr}"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn writefile_uses_r8_r9() {
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        cpu.mem.write(0x5000, b"abcd");
        cpu.r[RDX] = 0x5000;      // buf
        cpu.r[8] = 4;             // len  (R8, NOT RBX)
        cpu.r[9] = 0x6000;        // written*
        let ret = dispatch_thunk(&mut cpu, TH_WRITEFILE);
        assert_eq!(ret, 1);
        assert_eq!(cpu.output, b"abcd");
        assert_eq!(cpu.mem.r32(0x6000), 4);
    }

    #[test]
    fn exit_process_sets_code() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 42;
        dispatch_thunk(&mut cpu, TH_EXITPROCESS);
        assert_eq!(cpu.exit_code, Some(42));
        assert!(cpu.halted);
    }

    #[test]
    fn syscall_write_exit() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.write(0x7000, b"hi");
        cpu.r[RAX] = 1; cpu.r[RSI] = 0x7000; cpu.r[RDX] = 2;
        syscall(&mut cpu).unwrap();
        assert_eq!(cpu.r[RAX], 2);
        assert_eq!(cpu.output, b"hi");
        cpu.r[RAX] = 2; cpu.r[RDI] = 7;
        syscall(&mut cpu).unwrap();
        assert_eq!(cpu.exit_code, Some(7));
        assert!(cpu.halted);
    }

    #[test]
    fn alloc_is_zeroed_and_bumps() {
        let mut cpu = Cpu::new(GuestMemory::new());
        let p1 = alloc(&mut cpu, 100);
        let p2 = alloc(&mut cpu, 100);
        assert!(p2 > p1);
        assert_eq!(cpu.mem.r64(p1), 0);
    }

    /// Unique temp path for file-I/O tests (no external crates).
    fn temp_path(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        p.push(format!("simorgh_test_{tag}_{}_{n}.bin", std::process::id()));
        p
    }

    #[test]
    fn createfile_readfile_closehandle() {
        let path = temp_path("read");
        std::fs::write(&path, b"HELLO-ASSET-1234").unwrap();
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        // guest path string "C:\<hostpath>" -> map_guest_path strips drive + leading slash
        let guest_path = format!("Z:\\{}", path.display());
        cpu.mem.write(0x4000, guest_path.as_bytes());
        cpu.mem.w8(0x4000 + guest_path.len() as u64, 0);
        cpu.r[RCX] = 0x4000;          // lpFileName
        cpu.r[RDX] = 0x8000_0000;     // GENERIC_READ
        cpu.r[8] = 0;                 // share
        cpu.r[9] = 0;                 // security
        // disposition is arg4 (stack on x64 beyond R9) — set via stack
        cpu.r[crate::cpu::RSP] = 0x9000;
        cpu.mem.w64(0x9000 + 40, 3);  // arg4 = OPEN_EXISTING at [rsp+ret8+shadow32]
        let h = dispatch_thunk(&mut cpu, TH_CREATEFILEA);
        assert_ne!(h, u64::MAX, "CreateFileA failed: {:?}", cpu.last_error);
        // ReadFile(h, buf, 16, &read, 0)
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 16; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);  // arg4 = lpOverlapped = 0
        let ok = dispatch_thunk(&mut cpu, TH_READFILE);
        assert_eq!(ok, 1);
        assert_eq!(cpu.mem.r32(0x6000), 16);
        assert_eq!(&cpu.mem.read(0x5000, 16), b"HELLO-ASSET-1234");
        // CloseHandle
        cpu.r[RCX] = h;
        assert_eq!(dispatch_thunk(&mut cpu, TH_CLOSEHANDLE), 1);
        assert!(!cpu.files.contains_key(&h));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writefile_to_handle_then_getsize_setpointer() {
        let path = temp_path("write");
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        let guest_path = format!("Z:\\{}", path.display());
        cpu.mem.write(0x4000, guest_path.as_bytes());
        cpu.mem.w8(0x4000 + guest_path.len() as u64, 0);
        cpu.r[crate::cpu::RSP] = 0x9000;
        cpu.r[RCX] = 0x4000; cpu.r[RDX] = 0xC000_0000; // GENERIC_READ|GENERIC_WRITE
        cpu.mem.w64(0x9000 + 40, 2);  // CREATE_ALWAYS
        let h = dispatch_thunk(&mut cpu, TH_CREATEFILEA);
        assert_ne!(h, u64::MAX);
        // WriteFile(h, "DATA", 4, &written, 0)
        cpu.mem.write(0x5000, b"DATA");
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 4; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_WRITEFILE), 1);
        assert_eq!(cpu.mem.r32(0x6000), 4);
        // GetFileSize(h, &high)
        cpu.r[RCX] = h; cpu.r[RDX] = 0x7000;
        let sz = dispatch_thunk(&mut cpu, TH_GETFILESIZE);
        assert_eq!(sz, 4);
        // SetFilePointer(h, 0, 0, FILE_BEGIN) then ReadFile back
        cpu.r[RCX] = h; cpu.r[RDX] = 0; cpu.r[8] = 0; cpu.r[9] = 0;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETFILEPOINTER), 0);
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 4; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_READFILE), 1);
        assert_eq!(&cpu.mem.read(0x5000, 4), b"DATA");
        cpu.r[RCX] = h; dispatch_thunk(&mut cpu, TH_CLOSEHANDLE);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn getsysteminfo_x64() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mode = 64;
        cpu.r[RCX] = 0x8000;
        dispatch_thunk(&mut cpu, TH_GETSYSTEMINFO);
        assert_eq!(cpu.mem.r16(0x8000), 9);          // PROCESSOR_ARCHITECTURE_AMD64
        assert_eq!(cpu.mem.r32(0x8004), 4096);       // page size
        assert_eq!(cpu.mem.r32(0x8000 + 32), 4);     // num processors
        assert_eq!(cpu.mem.r32(0x8000 + 40), 65536); // allocation granularity
    }

    #[test]
    fn getversionex_and_processor_feature() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 0x8000;
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETVERSIONEXA), 1);
        assert_eq!(cpu.mem.r32(0x8004), 10);  // major
        assert_eq!(cpu.mem.r32(0x8010), 2);   // VER_PLATFORM_WIN32_NT
        cpu.r[RCX] = 10;                      // PF_XMMI64_INSTRUCTIONS_AVAILABLE (SSE2)
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISPROCESSORFEATUREPRESENT), 1);
        cpu.r[RCX] = 9999;                    // unknown feature
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISPROCESSORFEATUREPRESENT), 0);
    }

    #[test]
    fn virtualprotect_and_pseudo_handles() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 0x1000; cpu.r[RDX] = 4096; cpu.r[8] = 0x20; cpu.r[9] = 0x9000;
        assert_eq!(dispatch_thunk(&mut cpu, TH_VIRTUALPROTECT), 1);
        assert_eq!(cpu.mem.r32(0x9000), 0x40); // old protect = EXECUTE_READWRITE
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETCURRENTPROCESS), u64::MAX);
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISDEBUGGERPRESENT), 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETCURRENTPROCESSID), 1000);
        // SetUnhandledExceptionFilter returns the previously registered filter.
        cpu.r[RCX] = 0x1234;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETUNHANDLEDEXCEPTIONFILTER), 0);
        cpu.r[RCX] = 0x5678;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETUNHANDLEDEXCEPTIONFILTER), 0x1234);
        assert_eq!(cpu.unhandled_filter, 0x5678);
    }
}

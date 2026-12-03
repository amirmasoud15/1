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
// ---- stage 8: registry (advapi32) ----
pub const TH_REGOPENKEYEXA: u32 = 200;
pub const TH_REGOPENKEYEXW: u32 = 201;
pub const TH_REGQUERYVALUEEXA: u32 = 202;
pub const TH_REGQUERYVALUEEXW: u32 = 203;
pub const TH_REGCLOSEKEY: u32 = 204;
pub const TH_REGCREATEKEYEXA: u32 = 205;
pub const TH_REGCREATEKEYEXW: u32 = 206;
pub const TH_REGSETVALUEEXA: u32 = 207;
pub const TH_REGSETVALUEEXW: u32 = 208;
pub const TH_REGENUMKEYEXA: u32 = 209;
pub const TH_REGENUMKEYEXW: u32 = 210;
pub const TH_REGENUMVALUEA: u32 = 211;
pub const TH_REGENUMVALUEW: u32 = 212;
pub const TH_REGDELETEKEYA: u32 = 213;
pub const TH_REGDELETEKEYW: u32 = 214;
pub const TH_REGDELETEVALUEA: u32 = 215;
pub const TH_REGDELETEVALUEW: u32 = 216;
pub const TH_REGQUERYINFOKEYA: u32 = 217;
pub const TH_REGQUERYINFOKEYW: u32 = 218;
pub const TH_REGFLUSHKEY: u32 = 219;
// ---- COM (ole32) ----
pub const TH_COINITIALIZE: u32 = 220;
pub const TH_COINITIALIZEEX: u32 = 221;
pub const TH_COUNINITIALIZE: u32 = 222;
pub const TH_COCREATEINSTANCE: u32 = 223;
pub const TH_COTASKMEMALLOC: u32 = 224;
pub const TH_COTASKMEMFREE: u32 = 225;
pub const TH_COTASKMEMREALLOC: u32 = 226;
pub const TH_SHGETMALLOC: u32 = 227;
pub const TH_COGETMALLOC: u32 = 228;
pub const TH_CLSIDFROMSTRING: u32 = 229;
pub const TH_STRINGFROMGUID2: u32 = 230;
pub const TH_CLSIDFROMPROGID: u32 = 231;
pub const TH_PROGIDFROMCLSID: u32 = 232;
pub const TH_COINITIALIZESECURITY: u32 = 233;
pub const TH_COSETPROXYBLANKET: u32 = 234;
pub const TH_OLEINITIALIZE: u32 = 235;
pub const TH_OLEUNINITIALIZE: u32 = 236;
// ---- shell32 / shlwapi ----
pub const TH_SHGETFOLDERPATHA: u32 = 237;
pub const TH_SHGETFOLDERPATHW: u32 = 238;
pub const TH_SHGETSPECIALFOLDERPATHA: u32 = 239;
pub const TH_SHGETSPECIALFOLDERPATHW: u32 = 240;
pub const TH_SHGETKNOWNFOLDERPATH: u32 = 241;
pub const TH_PATHFILEEXISTSA: u32 = 242;
pub const TH_PATHFILEEXISTSW: u32 = 243;
// ---- kernel32 file mapping ----
pub const TH_CREATEFILEMAPPINGA: u32 = 244;
pub const TH_CREATEFILEMAPPINGW: u32 = 245;
pub const TH_MAPVIEWOFFILE: u32 = 246;
pub const TH_UNMAPVIEWOFFILE: u32 = 247;
pub const TH_FLUSHVIEWOFFILE: u32 = 248;
pub const TH_OPENFILEMAPPINGA: u32 = 249;
pub const TH_OPENFILEMAPPINGW: u32 = 250;
// ---- kernel32 heaps ----
pub const TH_HEAPCREATE: u32 = 251;
pub const TH_HEAPDESTROY: u32 = 252;
pub const TH_HEAPREALLOC: u32 = 253;
pub const TH_HEAPSIZE: u32 = 254;
pub const TH_HEAPVALIDATE: u32 = 255;
pub const TH_GETPROCESSHEAPS: u32 = 256;
// ---- kernel32 env / dir / attrs / time / names ----
pub const TH_GETENVIRONMENTVARIABLEA: u32 = 257;
pub const TH_GETENVIRONMENTVARIABLEW: u32 = 258;
pub const TH_SETENVIRONMENTVARIABLEA: u32 = 259;
pub const TH_SETENVIRONMENTVARIABLEW: u32 = 260;
pub const TH_GETENVIRONMENTSTRINGSA: u32 = 261;
pub const TH_GETENVIRONMENTSTRINGSW: u32 = 262;
pub const TH_FREEENVIRONMENTSTRINGSA: u32 = 263;
pub const TH_FREEENVIRONMENTSTRINGSW: u32 = 264;
pub const TH_GETCURRENTDIRECTORYA: u32 = 265;
pub const TH_GETCURRENTDIRECTORYW: u32 = 266;
pub const TH_SETCURRENTDIRECTORYA: u32 = 267;
pub const TH_SETCURRENTDIRECTORYW: u32 = 268;
pub const TH_GETTEMPPATHA: u32 = 269;
pub const TH_GETTEMPPATHW: u32 = 270;
pub const TH_GETTEMPFILENAMEA: u32 = 271;
pub const TH_GETTEMPFILENAMEW: u32 = 272;
pub const TH_GETFILEATTRIBUTESA: u32 = 273;
pub const TH_GETFILEATTRIBUTESW: u32 = 274;
pub const TH_GETFILEATTRIBUTESEXA: u32 = 275;
pub const TH_GETFILEATTRIBUTESEXW: u32 = 276;
pub const TH_GETFULLPATHNAMEA: u32 = 277;
pub const TH_GETFULLPATHNAMEW: u32 = 278;
pub const TH_GETCOMPUTERNAMEA: u32 = 279;
pub const TH_GETCOMPUTERNAMEW: u32 = 280;
pub const TH_GETUSERNAMEA: u32 = 281;
pub const TH_GETUSERNAMEW: u32 = 282;
pub const TH_GETVERSION: u32 = 283;
pub const TH_FILETIMETOSYSTEMTIME: u32 = 284;
pub const TH_SYSTEMTIMETOFILETIME: u32 = 285;
pub const TH_FILETIMETOLOCALFILETIME: u32 = 286;
pub const TH_GETLOCALTIME: u32 = 287;
pub const TH_GETSYSTEMTIME: u32 = 288;
pub const TH_MULTIBYTETOWIDECHAR: u32 = 289;
pub const TH_WIDECHARTOMULTIBYTE: u32 = 290;
// ---- user32 breadth ----
pub const TH_SYSTEMPARAMETERSINFOA: u32 = 291;
pub const TH_SYSTEMPARAMETERSINFOW: u32 = 292;
pub const TH_GETWINDOWLONGW: u32 = 293;
pub const TH_SETWINDOWLONGW: u32 = 294;
pub const TH_GETPARENT: u32 = 295;
pub const TH_SETPARENT: u32 = 296;
pub const TH_ISWINDOW: u32 = 297;
pub const TH_ISWINDOWVISIBLE: u32 = 298;
pub const TH_ISWINDOWENABLED: u32 = 299;
pub const TH_ENABLEWINDOW: u32 = 300;
pub const TH_GETACTIVEWINDOW: u32 = 301;
pub const TH_SETACTIVEWINDOW: u32 = 302;
pub const TH_GETFOCUS: u32 = 303;
pub const TH_GETWINDOWTHREADPROCESSID: u32 = 304;
pub const TH_GETQUEUESTATUS: u32 = 305;
pub const TH_MSGWAITFORMULTIPLEOBJECTS: u32 = 306;
pub const TH_GETLASTACTIVEPOPUP: u32 = 307;
pub const TH_GETKEYNAMETEXTA: u32 = 308;
pub const TH_GETKEYNAMETEXTW: u32 = 309;
pub const TH_MESSAGEBOXW: u32 = 310;
pub const TH_GETTOPWINDOW: u32 = 311;
pub const TH_SETTIMER: u32 = 312;
pub const TH_KILLTIMER: u32 = 313;
pub const TH_GETDLGITEM: u32 = 314;
pub const TH_SENDMESSAGEW: u32 = 315;
pub const TH_POSTMESSAGEW: u32 = 316;
// ---- gdi32 fonts / text / shapes ----
pub const TH_CREATEFONTA: u32 = 317;
pub const TH_CREATEFONTW: u32 = 318;
pub const TH_GETTEXTMETRICSA: u32 = 319;
pub const TH_GETTEXTMETRICSW: u32 = 320;
pub const TH_GETTEXTEXTENTPOINT32A: u32 = 321;
pub const TH_GETTEXTEXTENTPOINT32W: u32 = 322;
pub const TH_SETBKMODE: u32 = 323;
pub const TH_GETBKMODE: u32 = 324;
pub const TH_SETTEXTALIGN: u32 = 325;
pub const TH_GETTEXTALIGN: u32 = 326;
pub const TH_DRAWTEXTA: u32 = 327;
pub const TH_DRAWTEXTW: u32 = 328;
pub const TH_EXTTEXTOUTA: u32 = 329;
pub const TH_EXTTEXTOUTW: u32 = 330;
pub const TH_CREATEPEN: u32 = 331;
pub const TH_CREATEBRUSHINDIRECT: u32 = 332;
pub const TH_RECTANGLE: u32 = 333;
pub const TH_ELLIPSE: u32 = 334;
pub const TH_MOVETOEX: u32 = 335;
pub const TH_LINETO: u32 = 336;
pub const TH_GETOBJECTW: u32 = 337;
pub const TH_TEXTOUTW: u32 = 338;
// ---- stage 9: x64 SEH / loader / resources ----
pub const TH_RTLLOOKUPFUNCTIONENTRY: u32 = 339;
pub const TH_RTLVIRTUALUNWIND: u32 = 340;
pub const TH_RTLADDFUNCTIONTABLE: u32 = 341;
pub const TH_RTLDELETEFUNCTIONTABLE: u32 = 342;
pub const TH_RTLUNWINDEX: u32 = 343;
pub const TH_RTLRAISEEXCEPTION: u32 = 344;
pub const TH_RTLCAPTURECONTEXT: u32 = 345;
pub const TH_RTLRESTORECONTEXT: u32 = 346;
pub const TH_RTLPCFILEHEADER: u32 = 347;
pub const TH_C_SPECIFIC_HANDLER: u32 = 348;
pub const TH_CXXFRAMEHANDLER3: u32 = 349;
pub const TH_CXXFRAMEHANDLER4: u32 = 350;
pub const TH_FINDRESOURCEA: u32 = 351;
pub const TH_FINDRESOURCEW: u32 = 352;
pub const TH_FINDRESOURCEEXA: u32 = 353;
pub const TH_FINDRESOURCEEXW: u32 = 354;
pub const TH_LOADRESOURCE: u32 = 355;
pub const TH_LOCKRESOURCE: u32 = 356;
pub const TH_SIZEOFRESOURCE: u32 = 357;
pub const TH_FREERESOURCE: u32 = 358;
pub const TH_LOADSTRINGA: u32 = 359;
pub const TH_LOADSTRINGW: u32 = 360;
pub const TH_LOADICONW: u32 = 361;
pub const TH_LOADIMAGEA: u32 = 362;
pub const TH_LOADIMAGEW: u32 = 363;
pub const TH_LOADBITMAPA: u32 = 364;
pub const TH_LOADBITMAPW: u32 = 365;
pub const TH_LOADMENUA: u32 = 366;
pub const TH_LOADMENUW: u32 = 367;
pub const TH_DESTROYMENU: u32 = 368;
pub const TH_GETFILEVERSIONINFOSIZEA: u32 = 369;
pub const TH_GETFILEVERSIONINFOSIZEW: u32 = 370;
pub const TH_GETFILEVERSIONINFOA: u32 = 371;
pub const TH_GETFILEVERSIONINFOW: u32 = 372;
pub const TH_VERQUERYVALUEA: u32 = 373;
pub const TH_VERQUERYVALUEW: u32 = 374;
// Stage 12: filesystem enumeration / directory / 64-bit file APIs
pub const TH_FINDFIRSTFILEA: u32 = 375;
pub const TH_FINDFIRSTFILEW: u32 = 376;
pub const TH_FINDNEXTFILEA: u32 = 377;
pub const TH_FINDNEXTFILEW: u32 = 378;
pub const TH_FINDCLOSE: u32 = 379;
pub const TH_CREATEDIRECTORYA: u32 = 380;
pub const TH_CREATEDIRECTORYW: u32 = 381;
pub const TH_REMOVEDIRECTORYA: u32 = 382;
pub const TH_REMOVEDIRECTORYW: u32 = 383;
pub const TH_DELETEFILEA: u32 = 384;
pub const TH_DELETEFILEW: u32 = 385;
pub const TH_GETFILESIZEEX: u32 = 386;
pub const TH_SETFILEPOINTEREX: u32 = 387;
pub const TH_SETENDOFFILE: u32 = 388;
pub const TH_MOVEFILEA: u32 = 389;
pub const TH_MOVEFILEW: u32 = 390;
pub const TH_COPYFILEA: u32 = 391;
pub const TH_COPYFILEW: u32 = 392;
pub const TH_CXXTHROWEXCEPTION: u32 = 393;
// stage 17: modern graphics entry points
pub const TH_CREATEDXGIFACTORY: u32 = 394;
pub const TH_CREATEDXGIFACTORY1: u32 = 395;
pub const TH_CREATEDXGIFACTORY2: u32 = 396;
pub const TH_DXGIDECLAREADAPTERREMOVAL: u32 = 397;
pub const TH_D3D11CREATEDEVICE: u32 = 398;
pub const TH_D3D11CREATEDEVICEANDSWAPCHAIN: u32 = 399;
pub const TH_D3DCOMPILE: u32 = 400;
pub const TH_D3DCREATEBLOB: u32 = 401;
pub const TH_D3DGETBLOBPART: u32 = 402;
pub const TH_D3DSTRIPSHADER: u32 = 403;
pub const TH_D3DREFLECT: u32 = 404;
pub const TH_D3DPREPROCESS: u32 = 405;
pub const TH_D3DDISASSEMBLE: u32 = 406;
pub const TH_DXGIGETDEBUGINTERFACE1: u32 = 407;
pub const TH_D3D11ON12CREATEDEVICE: u32 = 408;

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
    (TH_CREATEDXGIFACTORY, "dxgi!CreateDXGIFactory"),
    (TH_CREATEDXGIFACTORY1, "dxgi!CreateDXGIFactory1"),
    (TH_CREATEDXGIFACTORY2, "dxgi!CreateDXGIFactory2"),
    (TH_DXGIDECLAREADAPTERREMOVAL, "dxgi!DXGIDeclareAdapterRemovalSupport"),
    (TH_DXGIGETDEBUGINTERFACE1, "dxgi!DXGIGetDebugInterface1"),
    (TH_D3D11CREATEDEVICE, "d3d11!D3D11CreateDevice"),
    (TH_D3D11CREATEDEVICEANDSWAPCHAIN, "d3d11!D3D11CreateDeviceAndSwapChain"),
    (TH_D3D11ON12CREATEDEVICE, "d3d11!D3D11On12CreateDevice"),
    (TH_D3DCOMPILE, "d3dcompiler_47!D3DCompile"),
    (TH_D3DCOMPILE, "d3dcompiler_43!D3DCompile"),
    (TH_D3DCOMPILE, "d3dcompiler_46!D3DCompile"),
    (TH_D3DCREATEBLOB, "d3dcompiler_47!D3DCreateBlob"),
    (TH_D3DCREATEBLOB, "d3dcompiler_43!D3DCreateBlob"),
    (TH_D3DGETBLOBPART, "d3dcompiler_47!D3DGetBlobPart"),
    (TH_D3DGETBLOBPART, "d3dcompiler_43!D3DGetBlobPart"),
    (TH_D3DSTRIPSHADER, "d3dcompiler_47!D3DStripShader"),
    (TH_D3DSTRIPSHADER, "d3dcompiler_43!D3DStripShader"),
    (TH_D3DREFLECT, "d3dcompiler_47!D3DReflect"),
    (TH_D3DREFLECT, "d3dcompiler_43!D3DReflect"),
    (TH_D3DPREPROCESS, "d3dcompiler_47!D3DPreprocess"),
    (TH_D3DDISASSEMBLE, "d3dcompiler_47!D3DDisassemble"),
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
    // stage 8: advapi32 registry
    (TH_REGOPENKEYEXA, "advapi32!RegOpenKeyExA"),
    (TH_REGOPENKEYEXW, "advapi32!RegOpenKeyExW"),
    (TH_REGQUERYVALUEEXA, "advapi32!RegQueryValueExA"),
    (TH_REGQUERYVALUEEXW, "advapi32!RegQueryValueExW"),
    (TH_REGCLOSEKEY, "advapi32!RegCloseKey"),
    (TH_REGCREATEKEYEXA, "advapi32!RegCreateKeyExA"),
    (TH_REGCREATEKEYEXW, "advapi32!RegCreateKeyExW"),
    (TH_REGSETVALUEEXA, "advapi32!RegSetValueExA"),
    (TH_REGSETVALUEEXW, "advapi32!RegSetValueExW"),
    (TH_REGENUMKEYEXA, "advapi32!RegEnumKeyExA"),
    (TH_REGENUMKEYEXW, "advapi32!RegEnumKeyExW"),
    (TH_REGENUMVALUEA, "advapi32!RegEnumValueA"),
    (TH_REGENUMVALUEW, "advapi32!RegEnumValueW"),
    (TH_REGDELETEKEYA, "advapi32!RegDeleteKeyA"),
    (TH_REGDELETEKEYW, "advapi32!RegDeleteKeyW"),
    (TH_REGDELETEVALUEA, "advapi32!RegDeleteValueA"),
    (TH_REGDELETEVALUEW, "advapi32!RegDeleteValueW"),
    (TH_REGQUERYINFOKEYA, "advapi32!RegQueryInfoKeyA"),
    (TH_REGQUERYINFOKEYW, "advapi32!RegQueryInfoKeyW"),
    (TH_REGFLUSHKEY, "advapi32!RegFlushKey"),
    // ole32 COM
    (TH_COINITIALIZE, "ole32!CoInitialize"),
    (TH_COINITIALIZEEX, "ole32!CoInitializeEx"),
    (TH_COUNINITIALIZE, "ole32!CoUninitialize"),
    (TH_COCREATEINSTANCE, "ole32!CoCreateInstance"),
    (TH_COTASKMEMALLOC, "ole32!CoTaskMemAlloc"),
    (TH_COTASKMEMFREE, "ole32!CoTaskMemFree"),
    (TH_COTASKMEMREALLOC, "ole32!CoTaskMemRealloc"),
    (TH_SHGETMALLOC, "shell32!SHGetMalloc"),
    (TH_COGETMALLOC, "ole32!CoGetMalloc"),
    (TH_CLSIDFROMSTRING, "ole32!CLSIDFromString"),
    (TH_STRINGFROMGUID2, "ole32!StringFromGUID2"),
    (TH_CLSIDFROMPROGID, "ole32!CLSIDFromProgID"),
    (TH_PROGIDFROMCLSID, "ole32!ProgIDFromCLSID"),
    (TH_COINITIALIZESECURITY, "ole32!CoInitializeSecurity"),
    (TH_COSETPROXYBLANKET, "ole32!CoSetProxyBlanket"),
    (TH_OLEINITIALIZE, "ole32!OleInitialize"),
    (TH_OLEUNINITIALIZE, "ole32!OleUninitialize"),
    // shell32 / shlwapi
    (TH_SHGETFOLDERPATHA, "shell32!SHGetFolderPathA"),
    (TH_SHGETFOLDERPATHW, "shell32!SHGetFolderPathW"),
    (TH_SHGETSPECIALFOLDERPATHA, "shell32!SHGetSpecialFolderPathA"),
    (TH_SHGETSPECIALFOLDERPATHW, "shell32!SHGetSpecialFolderPathW"),
    (TH_SHGETKNOWNFOLDERPATH, "shell32!SHGetKnownFolderPath"),
    (TH_PATHFILEEXISTSA, "shlwapi!PathFileExistsA"),
    (TH_PATHFILEEXISTSW, "shlwapi!PathFileExistsW"),
    // kernel32 file mapping
    (TH_CREATEFILEMAPPINGA, "kernel32!CreateFileMappingA"),
    (TH_CREATEFILEMAPPINGW, "kernel32!CreateFileMappingW"),
    (TH_MAPVIEWOFFILE, "kernel32!MapViewOfFile"),
    (TH_UNMAPVIEWOFFILE, "kernel32!UnmapViewOfFile"),
    (TH_FLUSHVIEWOFFILE, "kernel32!FlushViewOfFile"),
    (TH_OPENFILEMAPPINGA, "kernel32!OpenFileMappingA"),
    (TH_OPENFILEMAPPINGW, "kernel32!OpenFileMappingW"),
    // kernel32 heaps
    (TH_HEAPCREATE, "kernel32!HeapCreate"),
    (TH_HEAPDESTROY, "kernel32!HeapDestroy"),
    (TH_HEAPREALLOC, "kernel32!HeapReAlloc"),
    (TH_HEAPSIZE, "kernel32!HeapSize"),
    (TH_HEAPVALIDATE, "kernel32!HeapValidate"),
    (TH_GETPROCESSHEAPS, "kernel32!GetProcessHeaps"),
    // kernel32 env / dir / attrs / time / names
    (TH_GETENVIRONMENTVARIABLEA, "kernel32!GetEnvironmentVariableA"),
    (TH_GETENVIRONMENTVARIABLEW, "kernel32!GetEnvironmentVariableW"),
    (TH_SETENVIRONMENTVARIABLEA, "kernel32!SetEnvironmentVariableA"),
    (TH_SETENVIRONMENTVARIABLEW, "kernel32!SetEnvironmentVariableW"),
    (TH_GETENVIRONMENTSTRINGSA, "kernel32!GetEnvironmentStringsA"),
    (TH_GETENVIRONMENTSTRINGSW, "kernel32!GetEnvironmentStringsW"),
    (TH_FREEENVIRONMENTSTRINGSA, "kernel32!FreeEnvironmentStringsA"),
    (TH_FREEENVIRONMENTSTRINGSW, "kernel32!FreeEnvironmentStringsW"),
    (TH_GETCURRENTDIRECTORYA, "kernel32!GetCurrentDirectoryA"),
    (TH_GETCURRENTDIRECTORYW, "kernel32!GetCurrentDirectoryW"),
    (TH_SETCURRENTDIRECTORYA, "kernel32!SetCurrentDirectoryA"),
    (TH_SETCURRENTDIRECTORYW, "kernel32!SetCurrentDirectoryW"),
    (TH_GETTEMPPATHA, "kernel32!GetTempPathA"),
    (TH_GETTEMPPATHW, "kernel32!GetTempPathW"),
    (TH_GETTEMPFILENAMEA, "kernel32!GetTempFileNameA"),
    (TH_GETTEMPFILENAMEW, "kernel32!GetTempFileNameW"),
    (TH_GETFILEATTRIBUTESA, "kernel32!GetFileAttributesA"),
    (TH_GETFILEATTRIBUTESW, "kernel32!GetFileAttributesW"),
    (TH_GETFILEATTRIBUTESEXA, "kernel32!GetFileAttributesExA"),
    (TH_GETFILEATTRIBUTESEXW, "kernel32!GetFileAttributesExW"),
    (TH_GETFULLPATHNAMEA, "kernel32!GetFullPathNameA"),
    (TH_GETFULLPATHNAMEW, "kernel32!GetFullPathNameW"),
    (TH_GETCOMPUTERNAMEA, "kernel32!GetComputerNameA"),
    (TH_GETCOMPUTERNAMEW, "kernel32!GetComputerNameW"),
    (TH_GETUSERNAMEA, "advapi32!GetUserNameA"),
    (TH_GETUSERNAMEW, "advapi32!GetUserNameW"),
    (TH_GETVERSION, "kernel32!GetVersion"),
    (TH_FILETIMETOSYSTEMTIME, "kernel32!FileTimeToSystemTime"),
    (TH_SYSTEMTIMETOFILETIME, "kernel32!SystemTimeToFileTime"),
    (TH_FILETIMETOLOCALFILETIME, "kernel32!FileTimeToLocalFileTime"),
    (TH_GETLOCALTIME, "kernel32!GetLocalTime"),
    (TH_GETSYSTEMTIME, "kernel32!GetSystemTime"),
    (TH_MULTIBYTETOWIDECHAR, "kernel32!MultiByteToWideChar"),
    (TH_WIDECHARTOMULTIBYTE, "kernel32!WideCharToMultiByte"),
    // user32 breadth
    (TH_SYSTEMPARAMETERSINFOA, "user32!SystemParametersInfoA"),
    (TH_SYSTEMPARAMETERSINFOW, "user32!SystemParametersInfoW"),
    (TH_GETWINDOWLONGW, "user32!GetWindowLongW"),
    (TH_SETWINDOWLONGW, "user32!SetWindowLongW"),
    (TH_GETPARENT, "user32!GetParent"),
    (TH_SETPARENT, "user32!SetParent"),
    (TH_ISWINDOW, "user32!IsWindow"),
    (TH_ISWINDOWVISIBLE, "user32!IsWindowVisible"),
    (TH_ISWINDOWENABLED, "user32!IsWindowEnabled"),
    (TH_ENABLEWINDOW, "user32!EnableWindow"),
    (TH_GETACTIVEWINDOW, "user32!GetActiveWindow"),
    (TH_SETACTIVEWINDOW, "user32!SetActiveWindow"),
    (TH_GETFOCUS, "user32!GetFocus"),
    (TH_GETWINDOWTHREADPROCESSID, "user32!GetWindowThreadProcessId"),
    (TH_GETQUEUESTATUS, "user32!GetQueueStatus"),
    (TH_MSGWAITFORMULTIPLEOBJECTS, "user32!MsgWaitForMultipleObjects"),
    (TH_GETLASTACTIVEPOPUP, "user32!GetLastActivePopup"),
    (TH_GETKEYNAMETEXTA, "user32!GetKeyNameTextA"),
    (TH_GETKEYNAMETEXTW, "user32!GetKeyNameTextW"),
    (TH_MESSAGEBOXW, "user32!MessageBoxW"),
    (TH_GETTOPWINDOW, "user32!GetTopWindow"),
    (TH_SETTIMER, "user32!SetTimer"),
    (TH_KILLTIMER, "user32!KillTimer"),
    (TH_GETDLGITEM, "user32!GetDlgItem"),
    (TH_SENDMESSAGEW, "user32!SendMessageW"),
    (TH_POSTMESSAGEW, "user32!PostMessageW"),
    // gdi32 fonts / text / shapes
    (TH_CREATEFONTA, "gdi32!CreateFontA"),
    (TH_CREATEFONTW, "gdi32!CreateFontW"),
    (TH_GETTEXTMETRICSA, "gdi32!GetTextMetricsA"),
    (TH_GETTEXTMETRICSW, "gdi32!GetTextMetricsW"),
    (TH_GETTEXTEXTENTPOINT32A, "gdi32!GetTextExtentPoint32A"),
    (TH_GETTEXTEXTENTPOINT32W, "gdi32!GetTextExtentPoint32W"),
    (TH_SETBKMODE, "gdi32!SetBkMode"),
    (TH_GETBKMODE, "gdi32!GetBkMode"),
    (TH_SETTEXTALIGN, "gdi32!SetTextAlign"),
    (TH_GETTEXTALIGN, "gdi32!GetTextAlign"),
    (TH_DRAWTEXTA, "user32!DrawTextA"),
    (TH_DRAWTEXTW, "user32!DrawTextW"),
    (TH_EXTTEXTOUTA, "gdi32!ExtTextOutA"),
    (TH_EXTTEXTOUTW, "gdi32!ExtTextOutW"),
    (TH_CREATEPEN, "gdi32!CreatePen"),
    (TH_CREATEBRUSHINDIRECT, "gdi32!CreateBrushIndirect"),
    (TH_RECTANGLE, "gdi32!Rectangle"),
    (TH_ELLIPSE, "gdi32!Ellipse"),
    (TH_MOVETOEX, "gdi32!MoveToEx"),
    (TH_LINETO, "gdi32!LineTo"),
    (TH_GETOBJECTW, "gdi32!GetObjectW"),
    (TH_TEXTOUTW, "gdi32!TextOutW"),
    // stage 9
    (TH_RTLLOOKUPFUNCTIONENTRY, "ntdll!RtlLookupFunctionEntry"),
    (TH_RTLVIRTUALUNWIND, "ntdll!RtlVirtualUnwind"),
    (TH_RTLADDFUNCTIONTABLE, "ntdll!RtlAddFunctionTable"),
    (TH_RTLDELETEFUNCTIONTABLE, "ntdll!RtlDeleteFunctionTable"),
    (TH_RTLUNWINDEX, "ntdll!RtlUnwindEx"),
    (TH_RTLRAISEEXCEPTION, "ntdll!RtlRaiseException"),
    (TH_RTLCAPTURECONTEXT, "ntdll!RtlCaptureContext"),
    (TH_RTLRESTORECONTEXT, "ntdll!RtlRestoreContext"),
    (TH_RTLPCFILEHEADER, "ntdll!RtlPcToFileHeader"),
    (TH_C_SPECIFIC_HANDLER, "ntdll!__C_specific_handler"),
    (TH_CXXFRAMEHANDLER3, "msvcrt!__CxxFrameHandler3"),
    (TH_CXXFRAMEHANDLER4, "vcruntime140!__CxxFrameHandler4"),
    (TH_FINDRESOURCEA, "kernel32!FindResourceA"),
    (TH_FINDRESOURCEW, "kernel32!FindResourceW"),
    (TH_FINDRESOURCEEXA, "kernel32!FindResourceExA"),
    (TH_FINDRESOURCEEXW, "kernel32!FindResourceExW"),
    (TH_LOADRESOURCE, "kernel32!LoadResource"),
    (TH_LOCKRESOURCE, "kernel32!LockResource"),
    (TH_SIZEOFRESOURCE, "kernel32!SizeofResource"),
    (TH_FREERESOURCE, "kernel32!FreeResource"),
    (TH_LOADSTRINGA, "user32!LoadStringA"),
    (TH_LOADSTRINGW, "user32!LoadStringW"),
    (TH_LOADICONW, "user32!LoadIconW"),
    (TH_LOADIMAGEA, "user32!LoadImageA"),
    (TH_LOADIMAGEW, "user32!LoadImageW"),
    (TH_LOADBITMAPA, "gdi32!LoadBitmapA"),
    (TH_LOADBITMAPW, "gdi32!LoadBitmapW"),
    (TH_LOADMENUA, "user32!LoadMenuA"),
    (TH_LOADMENUW, "user32!LoadMenuW"),
    (TH_DESTROYMENU, "user32!DestroyMenu"),
    (TH_GETFILEVERSIONINFOSIZEA, "version!GetFileVersionInfoSizeA"),
    (TH_GETFILEVERSIONINFOSIZEW, "version!GetFileVersionInfoSizeW"),
    (TH_GETFILEVERSIONINFOA, "version!GetFileVersionInfoA"),
    (TH_GETFILEVERSIONINFOW, "version!GetFileVersionInfoW"),
    (TH_VERQUERYVALUEA, "version!VerQueryValueA"),
    (TH_VERQUERYVALUEW, "version!VerQueryValueW"),
    (TH_FINDFIRSTFILEA, "kernel32!FindFirstFileA"),
    (TH_FINDFIRSTFILEW, "kernel32!FindFirstFileW"),
    (TH_FINDNEXTFILEA, "kernel32!FindNextFileA"),
    (TH_FINDNEXTFILEW, "kernel32!FindNextFileW"),
    (TH_FINDCLOSE, "kernel32!FindClose"),
    (TH_CREATEDIRECTORYA, "kernel32!CreateDirectoryA"),
    (TH_CREATEDIRECTORYW, "kernel32!CreateDirectoryW"),
    (TH_REMOVEDIRECTORYA, "kernel32!RemoveDirectoryA"),
    (TH_REMOVEDIRECTORYW, "kernel32!RemoveDirectoryW"),
    (TH_DELETEFILEA, "kernel32!DeleteFileA"),
    (TH_DELETEFILEW, "kernel32!DeleteFileW"),
    (TH_GETFILESIZEEX, "kernel32!GetFileSizeEx"),
    (TH_SETFILEPOINTEREX, "kernel32!SetFilePointerEx"),
    (TH_SETENDOFFILE, "kernel32!SetEndOfFile"),
    (TH_MOVEFILEA, "kernel32!MoveFileA"),
    (TH_MOVEFILEW, "kernel32!MoveFileW"),
    (TH_COPYFILEA, "kernel32!CopyFileA"),
    (TH_COPYFILEW, "kernel32!CopyFileW"),
    (TH_CXXTHROWEXCEPTION, "msvcrt!_CxxThrowException"),
    (TH_CXXTHROWEXCEPTION, "vcruntime140!_CxxThrowException"),
    (TH_CXXTHROWEXCEPTION, "msvcr120!_CxxThrowException"),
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
        TH_FINDFIRSTFILEA | TH_FINDFIRSTFILEW => 2,
        TH_FINDNEXTFILEA | TH_FINDNEXTFILEW => 2,
        TH_FINDCLOSE => 1,
        TH_CREATEDIRECTORYA | TH_CREATEDIRECTORYW => 2,
        TH_REMOVEDIRECTORYA | TH_REMOVEDIRECTORYW => 1,
        TH_DELETEFILEA | TH_DELETEFILEW => 1,
        TH_GETFILESIZEEX => 2,
        TH_SETFILEPOINTEREX => 5,
        TH_SETENDOFFILE => 1,
        TH_MOVEFILEA | TH_MOVEFILEW => 2,
        TH_COPYFILEA | TH_COPYFILEW => 3,
        TH_CXXTHROWEXCEPTION => 2,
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
        TH_RTLLOOKUPFUNCTIONENTRY => 3,
        TH_RTLVIRTUALUNWIND => 8,
        TH_RTLADDFUNCTIONTABLE => 3,
        TH_RTLDELETEFUNCTIONTABLE => 1,
        TH_RTLUNWINDEX => 6,
        TH_RTLRAISEEXCEPTION => 1,
        TH_RTLCAPTURECONTEXT => 1,
        TH_RTLRESTORECONTEXT => 2,
        TH_RTLPCFILEHEADER => 2,
        TH_C_SPECIFIC_HANDLER | TH_CXXFRAMEHANDLER3 | TH_CXXFRAMEHANDLER4 => 4,
        TH_FINDRESOURCEA | TH_FINDRESOURCEW => 3,
        TH_FINDRESOURCEEXA | TH_FINDRESOURCEEXW => 4,
        TH_LOADRESOURCE | TH_SIZEOFRESOURCE => 2,
        TH_LOCKRESOURCE | TH_FREERESOURCE => 1,
        TH_LOADSTRINGA | TH_LOADSTRINGW => 4,
        TH_LOADICONW | TH_LOADBITMAPA | TH_LOADBITMAPW | TH_LOADMENUA | TH_LOADMENUW => 2,
        TH_LOADIMAGEA | TH_LOADIMAGEW => 6,
        TH_DESTROYMENU => 1,
        TH_GETFILEVERSIONINFOSIZEA | TH_GETFILEVERSIONINFOSIZEW => 2,
        TH_GETFILEVERSIONINFOA | TH_GETFILEVERSIONINFOW | TH_VERQUERYVALUEA | TH_VERQUERYVALUEW => 4,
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
        TH_CREATEDXGIFACTORY => 2,
        TH_CREATEDXGIFACTORY1 => 2,
        TH_CREATEDXGIFACTORY2 => 3,
        TH_DXGIDECLAREADAPTERREMOVAL => 0,
        TH_DXGIGETDEBUGINTERFACE1 => 3,
        TH_D3D11CREATEDEVICE => 10,
        TH_D3D11CREATEDEVICEANDSWAPCHAIN => 12,
        TH_D3D11ON12CREATEDEVICE => 10,
        TH_D3DCOMPILE => 11,
        TH_D3DCREATEBLOB => 2,
        TH_D3DGETBLOBPART => 5,
        TH_D3DSTRIPSHADER => 4,
        TH_D3DREFLECT => 4,
        TH_D3DPREPROCESS => 7,
        TH_D3DDISASSEMBLE => 5,
        id if id >= crate::vulkan::VK_TH_BASE
            && id < crate::vulkan::VK_TH_BASE + crate::vulkan::EXPORTS.len() as u32 =>
            crate::vulkan::nargs(id - crate::vulkan::VK_TH_BASE),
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
        // stage 8 nargs
        TH_REGOPENKEYEXA | TH_REGOPENKEYEXW => 5,
        TH_REGQUERYVALUEEXA | TH_REGQUERYVALUEEXW => 6,
        TH_REGCLOSEKEY => 1,
        TH_REGCREATEKEYEXA | TH_REGCREATEKEYEXW => 9,
        TH_REGSETVALUEEXA | TH_REGSETVALUEEXW => 6,
        TH_REGENUMKEYEXA | TH_REGENUMKEYEXW => 8,
        TH_REGENUMVALUEA | TH_REGENUMVALUEW => 8,
        TH_REGDELETEKEYA | TH_REGDELETEKEYW => 2,
        TH_REGDELETEVALUEA | TH_REGDELETEVALUEW => 2,
        TH_REGQUERYINFOKEYA | TH_REGQUERYINFOKEYW => 12,
        TH_REGFLUSHKEY => 1,
        TH_COINITIALIZE => 1,
        TH_COINITIALIZEEX => 2,
        TH_COUNINITIALIZE => 0,
        TH_COCREATEINSTANCE => 5,
        TH_COTASKMEMALLOC => 1,
        TH_COTASKMEMFREE => 1,
        TH_COTASKMEMREALLOC => 2,
        TH_SHGETMALLOC => 1,
        TH_COGETMALLOC => 2,
        TH_CLSIDFROMSTRING => 2,
        TH_STRINGFROMGUID2 => 3,
        TH_CLSIDFROMPROGID => 2,
        TH_PROGIDFROMCLSID => 2,
        TH_COINITIALIZESECURITY => 9,
        TH_COSETPROXYBLANKET => 8,
        TH_OLEINITIALIZE => 1,
        TH_OLEUNINITIALIZE => 0,
        TH_SHGETFOLDERPATHA | TH_SHGETFOLDERPATHW => 5,
        TH_SHGETSPECIALFOLDERPATHA | TH_SHGETSPECIALFOLDERPATHW => 4,
        TH_SHGETKNOWNFOLDERPATH => 4,
        TH_PATHFILEEXISTSA | TH_PATHFILEEXISTSW => 1,
        TH_CREATEFILEMAPPINGA | TH_CREATEFILEMAPPINGW => 6,
        TH_MAPVIEWOFFILE => 5,
        TH_UNMAPVIEWOFFILE => 1,
        TH_FLUSHVIEWOFFILE => 2,
        TH_OPENFILEMAPPINGA | TH_OPENFILEMAPPINGW => 3,
        TH_HEAPCREATE => 3,
        TH_HEAPDESTROY => 1,
        TH_HEAPREALLOC => 4,
        TH_HEAPSIZE => 3,
        TH_HEAPVALIDATE => 3,
        TH_GETPROCESSHEAPS => 2,
        TH_GETENVIRONMENTVARIABLEA | TH_GETENVIRONMENTVARIABLEW => 3,
        TH_SETENVIRONMENTVARIABLEA | TH_SETENVIRONMENTVARIABLEW => 2,
        TH_GETENVIRONMENTSTRINGSA | TH_GETENVIRONMENTSTRINGSW => 0,
        TH_FREEENVIRONMENTSTRINGSA | TH_FREEENVIRONMENTSTRINGSW => 1,
        TH_GETCURRENTDIRECTORYA | TH_GETCURRENTDIRECTORYW => 2,
        TH_SETCURRENTDIRECTORYA | TH_SETCURRENTDIRECTORYW => 1,
        TH_GETTEMPPATHA | TH_GETTEMPPATHW => 2,
        TH_GETTEMPFILENAMEA | TH_GETTEMPFILENAMEW => 4,
        TH_GETFILEATTRIBUTESA | TH_GETFILEATTRIBUTESW => 1,
        TH_GETFILEATTRIBUTESEXA | TH_GETFILEATTRIBUTESEXW => 3,
        TH_GETFULLPATHNAMEA | TH_GETFULLPATHNAMEW => 4,
        TH_GETCOMPUTERNAMEA | TH_GETCOMPUTERNAMEW => 2,
        TH_GETUSERNAMEA | TH_GETUSERNAMEW => 2,
        TH_GETVERSION => 0,
        TH_FILETIMETOSYSTEMTIME => 2,
        TH_SYSTEMTIMETOFILETIME => 2,
        TH_FILETIMETOLOCALFILETIME => 2,
        TH_GETLOCALTIME => 1,
        TH_GETSYSTEMTIME => 1,
        TH_MULTIBYTETOWIDECHAR => 6,
        TH_WIDECHARTOMULTIBYTE => 8,
        TH_SYSTEMPARAMETERSINFOA | TH_SYSTEMPARAMETERSINFOW => 4,
        TH_GETWINDOWLONGW | TH_SETWINDOWLONGW => 2,
        TH_GETPARENT => 1,
        TH_SETPARENT => 2,
        TH_ISWINDOW => 1,
        TH_ISWINDOWVISIBLE => 1,
        TH_ISWINDOWENABLED => 1,
        TH_ENABLEWINDOW => 2,
        TH_GETACTIVEWINDOW => 0,
        TH_SETACTIVEWINDOW => 1,
        TH_GETFOCUS => 0,
        TH_GETWINDOWTHREADPROCESSID => 2,
        TH_GETQUEUESTATUS => 1,
        TH_MSGWAITFORMULTIPLEOBJECTS => 5,
        TH_GETLASTACTIVEPOPUP => 1,
        TH_GETKEYNAMETEXTA | TH_GETKEYNAMETEXTW => 3,
        TH_MESSAGEBOXW => 4,
        TH_GETTOPWINDOW => 1,
        TH_SETTIMER => 4,
        TH_KILLTIMER => 2,
        TH_GETDLGITEM => 2,
        TH_SENDMESSAGEW => 4,
        TH_POSTMESSAGEW => 4,
        TH_CREATEFONTA | TH_CREATEFONTW => 14,
        TH_GETTEXTMETRICSA | TH_GETTEXTMETRICSW => 2,
        TH_GETTEXTEXTENTPOINT32A | TH_GETTEXTEXTENTPOINT32W => 4,
        TH_SETBKMODE => 2,
        TH_GETBKMODE => 1,
        TH_SETTEXTALIGN => 2,
        TH_GETTEXTALIGN => 1,
        TH_DRAWTEXTA | TH_DRAWTEXTW => 5,
        TH_EXTTEXTOUTA | TH_EXTTEXTOUTW => 7,
        TH_CREATEPEN => 3,
        TH_CREATEBRUSHINDIRECT => 1,
        TH_RECTANGLE => 5,
        TH_ELLIPSE => 5,
        TH_MOVETOEX => 3,
        TH_LINETO => 3,
        TH_GETOBJECTW => 3,
        TH_TEXTOUTW => 5,
        id if id >= crate::com::COMC_BASE && id < crate::com::COMC_BASE + 100 => crate::com::comc_nargs(id),
        id if id >= crate::input::COMI_BASE && id < crate::input::COMI_BASE + 200 => crate::input::comi_nargs(id),
        id if id >= crate::audio::COMA_BASE && id < crate::audio::COMA_BASE + 700 => crate::audio::coma_nargs(id),
        id if id >= crate::audio::COMW_BASE && id < crate::audio::COMW_BASE + 700 => crate::audio::comw_nargs(id),
        id if id >= crate::ddraw::COM_BASE && id < crate::ddraw::COM_BASE + 600 => crate::ddraw::com_nargs(id),
        id if id >= crate::d3d9::COM9_BASE && id < crate::d3d9::COM9_BASE + 1400 => crate::d3d9::com9_nargs(id),
        id if id >= crate::dxgi::COMX_BASE && id < crate::dxgi::COMX_BASE + 500 => crate::dxgi::comx_nargs(id),
        id if id >= crate::d3d11::COM11_BASE
            && id < crate::d3d11::COM11_BASE + crate::d3d11::K_COUNT * crate::d3d11::COM11_STRIDE =>
            crate::d3d11::com11_nargs(id),
        id if id >= crate::d3dcompiler::BLOB_RANGE.0 && id < crate::d3dcompiler::BLOB_RANGE.1 =>
            crate::d3dcompiler::blob_nargs(id),
        _ => 0,
    }
}

/// Human-readable name for a thunk id (profiler / diagnostics).
pub fn thunk_name(id: u32) -> String {
    if id >= crate::vulkan::VK_TH_BASE && id < crate::vulkan::VK_TH_BASE + crate::vulkan::EXPORTS.len() as u32 {
        let i = (id - crate::vulkan::VK_TH_BASE) as usize;
        return format!("vulkan-1!{}", crate::vulkan::EXPORTS[i]);
    }
    if id >= crate::dxgi::COMX_BASE && id < crate::dxgi::COMX_BASE + 500 {
        return format!("dxgi!com{}", id - crate::dxgi::COMX_BASE);
    }
    if id >= crate::d3d11::COM11_BASE
        && id < crate::d3d11::COM11_BASE + crate::d3d11::K_COUNT * crate::d3d11::COM11_STRIDE {
        return format!("d3d11!com{}", id - crate::d3d11::COM11_BASE);
    }
    for &(tid, name) in BUILTINS {
        if tid == id { return name.to_string(); }
    }
    format!("thunk#{id}")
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
        "FindFirstFileA" => TH_FINDFIRSTFILEA,
        "FindFirstFileW" => TH_FINDFIRSTFILEW,
        "FindNextFileA" => TH_FINDNEXTFILEA,
        "FindNextFileW" => TH_FINDNEXTFILEW,
        "FindClose" => TH_FINDCLOSE,
        "CreateDirectoryA" => TH_CREATEDIRECTORYA,
        "CreateDirectoryW" => TH_CREATEDIRECTORYW,
        "RemoveDirectoryA" => TH_REMOVEDIRECTORYA,
        "RemoveDirectoryW" => TH_REMOVEDIRECTORYW,
        "DeleteFileA" => TH_DELETEFILEA,
        "DeleteFileW" => TH_DELETEFILEW,
        "GetFileSizeEx" => TH_GETFILESIZEEX,
        "SetFilePointerEx" => TH_SETFILEPOINTEREX,
        "SetEndOfFile" => TH_SETENDOFFILE,
        "MoveFileA" => TH_MOVEFILEA,
        "MoveFileW" => TH_MOVEFILEW,
        "CopyFileA" => TH_COPYFILEA,
        "CopyFileW" => TH_COPYFILEW,
        "_CxxThrowException" => TH_CXXTHROWEXCEPTION,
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
            // Vulkan's ~90 entry points live in their own indexed table
            if let Some(i) = crate::vulkan::index_of(func) {
                return Some(crate::vulkan::VK_TH_BASE + i);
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

/// Record a warn-once note about a partially implemented API. Subsystems use
/// this so an accepted-but-not-executed call is visible in the run log instead
/// of silently pretending to work.
pub fn log_unimplemented(cpu: &mut Cpu, area: &str, what: &str) {
    let msg = format!("{area}: {what} is not implemented (call accepted)");
    if !cpu.warnings.contains(&msg) { cpu.warnings.push(msg); }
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
    // Register builtin HMODULEs for imported system DLLs so PEB.Ldr lists them
    // (modern programs walk the loader lists to find kernel32 & friends).
    for imp in &pe.imports {
        if crate::loader::is_builtin_dll(&imp.dll) { let _ = cpu.builtin_handle(&imp.dll); }
    }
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
    // Delay-load imports (stage 9): bind eagerly. The CRT's delay helper also
    // works at runtime via LoadLibrary/GetProcAddress, but pre-binding means
    // even helper-less delay descriptors resolve correctly.
    for imp in &pe.delay_imports {
        let hmod = cpu.load_library(&imp.dll);
        if imp.hmod_rva != 0 {
            cpu.mem.write_sz(base + imp.hmod_rva as u64, ptr_size as u8, hmod);
        }
        for (i, func) in imp.functions.iter().enumerate() {
            let addr = match cpu.resolve_import_addr(&imp.dll, func) {
                Some(a) => a,
                None => {
                    let label = format!("{}!{} (delay)", imp.dll, func);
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

/// Resolve a version-info filename to a module base (empty / own exe path ->
/// the main image; otherwise a loaded module by base name).
fn version_module(cpu: &Cpu, fname: &str) -> u64 {
    if fname.is_empty() { return cpu.image_base; }
    let lower = fname.to_lowercase();
    let exe = cpu.exe_path.to_lowercase();
    if lower == exe || lower.ends_with(&exe) || exe.ends_with(&lower) {
        return cpu.image_base;
    }
    let bn = match lower.rfind(|c| c == '/' || c == '\\') {
        Some(p) => &lower[p + 1..], None => &lower[..],
    };
    for m in &cpu.modules { if m.name == bn { return m.base; } }
    cpu.image_base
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

/// A file-mapping object (stage 8). Contents live in a guest buffer at `addr`.
#[derive(Clone)]
pub struct FileMap {
    pub file: Option<u64>,
    pub size: u64,
    pub name: String,
    pub addr: u64,
}

/// A mapped view of a FileMap (stage 8).
#[derive(Clone)]
pub struct MapView {
    pub map: u64,
    pub offset: u64,
    pub size: u64,
    pub addr: u64,
}

/// Seed the process environment block with the variables real apps probe.
pub fn seed_env() -> std::collections::HashMap<String, String> {
    let mut e = std::collections::HashMap::new();
    let pairs: &[(&str, &str)] = &[
        ("OS", "Windows_NT"),
        ("COMPUTERNAME", "SIMORGH-PC"),
        ("USERNAME", "simorgh"),
        ("USERPROFILE", "C:\\users\\simorgh"),
        ("HOMEDRIVE", "C:"),
        ("HOMEPATH", "\\users\\simorgh"),
        ("APPDATA", "C:\\users\\simorgh\\Application Data"),
        ("LOCALAPPDATA", "C:\\users\\simorgh\\Local Settings\\Application Data"),
        ("ALLUSERSPROFILE", "C:\\ProgramData"),
        ("PUBLIC", "C:\\users\\Public"),
        ("PROGRAMFILES", "C:\\Program Files"),
        ("PROGRAMFILES(X86)", "C:\\Program Files (x86)"),
        ("COMMONPROGRAMFILES", "C:\\Program Files\\Common Files"),
        ("SYSTEMROOT", "C:\\windows"),
        ("WINDIR", "C:\\windows"),
        ("SYSTEMDRIVE", "C:"),
        ("TEMP", "C:\\users\\simorgh\\Local Settings\\Temp"),
        ("TMP", "C:\\users\\simorgh\\Local Settings\\Temp"),
        ("COMSPEC", "C:\\windows\\system32\\cmd.exe"),
        ("PATHEXT", ".COM;.EXE;.BAT;.CMD;.VBS;.JS;.WS;.MSC"),
        ("PATH", "C:\\windows\\system32;C:\\windows;C:\\game"),
        ("NUMBER_OF_PROCESSORS", "4"),
        ("PROCESSOR_ARCHITECTURE", "x86"),
        ("PROCESSOR_IDENTIFIER", "x86 Family 6 Model 158 Stepping 9, Simorgh"),
        ("PROCESSOR_LEVEL", "6"),
        ("PROCESSOR_REVISION", "9e09"),
        ("PSMODULEPATH", "C:\\windows\\system32\\WindowsPowerShell\\v1.0\\Modules"),
        ("PROMPT", "$P$G"),
        ("SESSIONNAME", "Console"),
        ("LOGONSERVER", "\\\\SIMORGH-PC"),
    ];
    for &(k, v) in pairs { e.insert(k.to_string(), v.to_string()); }
    e
}

fn write_str(cpu: &mut Cpu, ptr: u64, s: &str, wide: bool) -> u64 {
    if wide {
        let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        if ptr != 0 { for (i, &u) in units.iter().enumerate() { cpu.mem.w16(ptr + i as u64 * 2, u); } }
        (units.len() - 1) as u64
    } else {
        if ptr != 0 { cpu.mem.write(ptr, s.as_bytes()); cpu.mem.w8(ptr + s.len() as u64, 0); }
        s.len() as u64
    }
}

fn get_env(cpu: &mut Cpu, wide: bool) -> u64 {
    let name = read_guest_str(cpu, arg(cpu, 0), wide);
    let buf = arg(cpu, 1);
    let cap = arg(cpu, 2) as usize;
    match cpu.env.get(&name.to_uppercase()).cloned().or_else(|| cpu.env.get(&name).cloned()) {
        Some(v) => {
            let need = if wide { v.encode_utf16().count() + 1 } else { v.len() + 1 };
            if buf == 0 || cap < need { return need as u64; }
            write_str(cpu, buf, &v, wide);
            (need - 1) as u64
        }
        None => { cpu.last_error = 203; 0 }
    }
}

fn set_env(cpu: &mut Cpu, wide: bool) -> u64 {
    let name = read_guest_str(cpu, arg(cpu, 0), wide);
    let val_ptr = arg(cpu, 1);
    if val_ptr == 0 { cpu.env.remove(&name); }
    else { let v = read_guest_str(cpu, val_ptr, wide); cpu.env.insert(name, v); }
    1
}

fn env_strings(cpu: &mut Cpu, wide: bool) -> u64 {
    let mut keys: Vec<&String> = cpu.env.keys().collect();
    keys.sort();
    if wide {
        let mut units: Vec<u16> = Vec::new();
        for k in keys {
            let s = format!("{k}={}", cpu.env[k]);
            units.extend(s.encode_utf16()); units.push(0);
        }
        units.push(0);
        let p = alloc(cpu, units.len() as u64 * 2);
        for (i, &u) in units.iter().enumerate() { cpu.mem.w16(p + i as u64 * 2, u); }
        p
    } else {
        let mut bytes: Vec<u8> = Vec::new();
        for k in keys {
            let s = format!("{k}={}", cpu.env[k]);
            bytes.extend_from_slice(s.as_bytes()); bytes.push(0);
        }
        bytes.push(0);
        let p = alloc(cpu, bytes.len() as u64);
        cpu.mem.write(p, &bytes);
        p
    }
}

/// Fill a WIN32_FIND_DATAA/W structure from a find entry.
fn write_find_data(cpu: &mut Cpu, e: &crate::fs::FindEntry, buf: u64, wide: bool) {
    if buf == 0 { return; }
    let total = if wide { 592usize } else { 318 };
    cpu.mem.write(buf, &vec![0u8; total]);
    cpu.mem.w32(buf, e.attrs);
    cpu.mem.w64(buf + 4, e.ft);
    cpu.mem.w64(buf + 12, e.ft);
    cpu.mem.w64(buf + 20, e.ft);
    cpu.mem.w32(buf + 28, (e.size >> 32) as u32);
    cpu.mem.w32(buf + 32, e.size as u32);
    write_str(cpu, buf + 44, &e.name, wide);
}

fn file_attrs(path: &str) -> u32 {
    let host = map_guest_path(path);
    match std::fs::metadata(&host) {
        Ok(m) => if m.is_dir() { 0x10 } else { 0x80 },
        Err(_) => 0xFFFF_FFFF,
    }
}

fn ft_to_system(ft: u64) -> [u16; 8] {
    // 100ns intervals since 1601-01-01 -> SYSTEMTIME
    let secs = ft / 10_000_000;
    let ms = (ft % 10_000_000 / 10_000) as u16;
    let days = (secs / 86400) as i64;
    let tod = secs % 86400;
    // days since 1601-01-01 -> days since 1970-01-01 (134774 days apart),
    // then Howard Hinnant's civil-from-days (z shifted to 0000-03-01 epoch).
    let z = days - 134774 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let dow = ((days + 1) % 7) as u16; // 1601-01-01 was Monday(1)
    [y as u16, m as u16, dow, d as u16, (tod / 3600) as u16, ((tod % 3600) / 60) as u16, (tod % 60) as u16, ms]
}

fn system_to_ft(st: &[u16; 8]) -> u64 {
    let (y, m, d) = (st[0] as i64, st[1] as i64, st[3] as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468 + 134774; // days since 1601-01-01
    let secs = days * 86400 + st[4] as i64 * 3600 + st[5] as i64 * 60 + st[6] as i64;
    (secs.max(0) as u64) * 10_000_000 + st[7] as u64 * 10_000
}

fn fill_systemtime(cpu: &mut Cpu, p: u64, st: &[u16; 8]) {
    for i in 0..8 { cpu.mem.w16(p + i as u64 * 2, st[i]); }
}

fn now_systemtime() -> [u16; 8] {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let ft = (now.as_secs() + 11_644_473_600) * 10_000_000 + (now.subsec_nanos() as u64) / 100;
    ft_to_system(ft)
}

/// kernel32 stage-8 extensions: file mapping, heaps, env, dir, attrs, time, names.
fn dispatch_sys(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_CREATEFILEMAPPINGA | TH_CREATEFILEMAPPINGW => {
            let wide = id == TH_CREATEFILEMAPPINGW;
            let hfile = arg(cpu, 0);
            let hi = arg(cpu, 3); let lo = arg(cpu, 4);
            let name = read_guest_str(cpu, arg(cpu, 5), wide);
            let mut size = (hi << 32) | (lo & 0xFFFF_FFFF);
            if size == 0 {
                size = cpu.files.get(&hfile).and_then(|f| f.metadata().ok()).map(|m| m.len()).unwrap_or(0);
            }
            if size == 0 { cpu.last_error = 87; return 0; }
            let addr = alloc(cpu, size);
            if let Some(f) = cpu.files.get_mut(&hfile) {
                use std::io::{Read, Seek};
                let _ = f.seek(std::io::SeekFrom::Start(0));
                let mut buf = vec![0u8; size as usize];
                let n = f.read(&mut buf).unwrap_or(0);
                cpu.mem.write(addr, &buf[..n]);
            }
            let h = cpu.next_map; cpu.next_map += 1;
            let file = if cpu.files.contains_key(&hfile) { Some(hfile) } else { None };
            cpu.filemaps.insert(h, FileMap { file, size, name, addr });
            cpu.last_error = 0;
            h
        }
        TH_OPENFILEMAPPINGA | TH_OPENFILEMAPPINGW => {
            let wide = id == TH_OPENFILEMAPPINGW;
            let name = read_guest_str(cpu, arg(cpu, 2), wide);
            let h = cpu.filemaps.iter().find(|(_, m)| m.name == name).map(|(&h, _)| h);
            match h { Some(h) => h, None => { cpu.last_error = 2; 0 } }
        }
        TH_MAPVIEWOFFILE => {
            let hmap = arg(cpu, 0);
            let off = (arg(cpu, 2) << 32) | (arg(cpu, 3) & 0xFFFF_FFFF);
            let mut size = arg(cpu, 4);
            let m = match cpu.filemaps.get(&hmap) { Some(m) => (m.addr, m.size), None => { cpu.last_error = 6; return 0; } };
            if size == 0 { size = m.1.saturating_sub(off); }
            if off + size > m.1 { cpu.last_error = 1132; return 0; }
            let addr = alloc(cpu, size.max(1));
            let data = cpu.mem.read(m.0 + off, size as usize);
            cpu.mem.write(addr, &data);
            cpu.views.insert(addr, MapView { map: hmap, offset: off, size, addr });
            addr
        }
        TH_UNMAPVIEWOFFILE => {
            let addr = arg(cpu, 0);
            if let Some(v) = cpu.views.remove(&addr) {
                if let Some(m) = cpu.filemaps.get(&v.map) {
                    let data = cpu.mem.read(addr, v.size as usize);
                    let dst = m.addr + v.offset;
                    cpu.mem.write(dst, &data);
                    if let Some(fh) = m.file {
                        if let Some(f) = cpu.files.get_mut(&fh) {
                            use std::io::{Seek, Write};
                            let _ = f.seek(std::io::SeekFrom::Start(v.offset));
                            let _ = f.write_all(&data);
                        }
                    }
                }
                1
            } else { 0 }
        }
        TH_FLUSHVIEWOFFILE => {
            let addr = arg(cpu, 0);
            if let Some(v) = cpu.views.get(&addr).cloned() {
                if let Some(m) = cpu.filemaps.get(&v.map) {
                    let data = cpu.mem.read(addr, v.size as usize);
                    let dst = m.addr + v.offset;
                    cpu.mem.write(dst, &data);
                    if let Some(fh) = m.file {
                        if let Some(f) = cpu.files.get_mut(&fh) {
                            use std::io::{Seek, Write};
                            let _ = f.seek(std::io::SeekFrom::Start(v.offset));
                            let _ = f.write_all(&data);
                        }
                    }
                }
                1
            } else { 0 }
        }
        TH_HEAPCREATE => { let h = cpu.next_heap; cpu.next_heap += 0x1000; cpu.last_error = 0; h }
        TH_HEAPDESTROY => 1,
        TH_HEAPREALLOC => {
            let old = arg(cpu, 2); let size = arg(cpu, 3);
            let oldsz = cpu.heap_sizes.get(&old).copied().unwrap_or(0) as usize;
            let newp = alloc(cpu, size);
            let n = oldsz.min(size as usize);
            if n > 0 && old != 0 { let d = cpu.mem.read(old, n); cpu.mem.write(newp, &d); }
            cpu.heap_sizes.remove(&old);
            cpu.heap_sizes.insert(newp, size);
            newp
        }
        TH_HEAPSIZE => { let p = arg(cpu, 2); cpu.heap_sizes.get(&p).copied().unwrap_or(u64::MAX) }
        TH_HEAPVALIDATE => 1,
        TH_GETPROCESSHEAPS => {
            let n = arg(cpu, 0) as usize; let ptr = arg(cpu, 1);
            if n > 0 && ptr != 0 { crate::ddraw::wptr(cpu, ptr, FAKE_HEAP); 1 } else { 1 }
        }
        TH_GETENVIRONMENTVARIABLEA => get_env(cpu, false),
        TH_GETENVIRONMENTVARIABLEW => get_env(cpu, true),
        TH_SETENVIRONMENTVARIABLEA => set_env(cpu, false),
        TH_SETENVIRONMENTVARIABLEW => set_env(cpu, true),
        TH_GETENVIRONMENTSTRINGSA => env_strings(cpu, false),
        TH_GETENVIRONMENTSTRINGSW => env_strings(cpu, true),
        TH_FREEENVIRONMENTSTRINGSA | TH_FREEENVIRONMENTSTRINGSW => 1,
        TH_GETCURRENTDIRECTORYA | TH_GETCURRENTDIRECTORYW => {
            let wide = id == TH_GETCURRENTDIRECTORYW;
            let cap = arg(cpu, 0) as usize; let buf = arg(cpu, 1);
            let d = cpu.cur_dir.clone();
            let need = if wide { d.encode_utf16().count() + 1 } else { d.len() + 1 };
            if buf == 0 || cap < need { return need as u64; }
            write_str(cpu, buf, &d, wide)
        }
        TH_SETCURRENTDIRECTORYA | TH_SETCURRENTDIRECTORYW => {
            let wide = id == TH_SETCURRENTDIRECTORYW;
            let p = read_guest_str(cpu, arg(cpu, 0), wide);
            cpu.cur_dir = p; 1
        }
        TH_GETTEMPPATHA | TH_GETTEMPPATHW => {
            let wide = id == TH_GETTEMPPATHW;
            let cap = arg(cpu, 0) as usize; let buf = arg(cpu, 1);
            let t = "C:\\users\\simorgh\\Local Settings\\Temp\\";
            let need = if wide { t.encode_utf16().count() + 1 } else { t.len() + 1 };
            if buf == 0 || cap < need { return need as u64; }
            write_str(cpu, buf, t, wide)
        }
        TH_GETTEMPFILENAMEA | TH_GETTEMPFILENAMEW => {
            let wide = id == TH_GETTEMPFILENAMEW;
            let path = read_guest_str(cpu, arg(cpu, 0), wide);
            let prefix = read_guest_str(cpu, arg(cpu, 1), wide);
            let unique = arg(cpu, 2) as u32;
            let buf = arg(cpu, 3);
            let pfx = if prefix.is_empty() { "tmp".to_string() } else { prefix.chars().take(3).collect() };
            let n = if unique != 0 { unique } else { (crate::sched::now_ns() & 0xFFFF) as u32 };
            let dir = if path.is_empty() { "C:\\users\\simorgh\\Local Settings\\Temp".to_string() } else { path };
            let name = format!("{dir}\\{pfx}{n:04X}.tmp");
            let host = map_guest_path(&name);
            let _ = std::fs::create_dir_all(std::path::Path::new(&host).parent().unwrap_or(std::path::Path::new(".")));
            let _ = std::fs::write(&host, b"");
            write_str(cpu, buf, &name, wide);
            n as u64
        }
        TH_GETFILEATTRIBUTESA | TH_GETFILEATTRIBUTESW => {
            let wide = id == TH_GETFILEATTRIBUTESW;
            let p = read_guest_str(cpu, arg(cpu, 0), wide);
            file_attrs(&p) as u64
        }
        TH_GETFILEATTRIBUTESEXA | TH_GETFILEATTRIBUTESEXW => {
            let wide = id == TH_GETFILEATTRIBUTESEXW;
            let p = read_guest_str(cpu, arg(cpu, 0), wide);
            let out = arg(cpu, 2);
            let host = map_guest_path(&p);
            match std::fs::metadata(&host) {
                Ok(m) => {
                    if out != 0 {
                        let attrs = if m.is_dir() { 0x10u32 } else { 0x80 };
                        cpu.mem.w32(out, attrs);
                        let ft = now_systemtime(); let ftv = system_to_ft(&ft);
                        for k in 0..3u64 { cpu.mem.w64(out + 4 + k * 8, ftv); }
                        let sz = m.len();
                        cpu.mem.w32(out + 28, (sz >> 32) as u32);
                        cpu.mem.w32(out + 32, sz as u32);
                    }
                    1
                }
                Err(_) => { cpu.last_error = 2; 0 }
            }
        }
        TH_GETFULLPATHNAMEA | TH_GETFULLPATHNAMEW => {
            let wide = id == TH_GETFULLPATHNAMEW;
            let p = read_guest_str(cpu, arg(cpu, 0), wide);
            let cap = arg(cpu, 1) as usize; let buf = arg(cpu, 2); let filepart = arg(cpu, 3);
            let full = if p.len() >= 2 && p.as_bytes()[1] == b':' { p.clone() }
                       else { format!("{}\\{}", cpu.cur_dir, p) };
            let need = if wide { full.encode_utf16().count() + 1 } else { full.len() + 1 };
            if buf == 0 || cap < need { return need as u64; }
            write_str(cpu, buf, &full, wide);
            if filepart != 0 {
                let pos = full.rfind('\\').map(|i| i + 1).unwrap_or(0);
                let off = if wide { full[..pos].encode_utf16().count() as u64 * 2 } else { pos as u64 };
                crate::ddraw::wptr(cpu, filepart, buf + off);
            }
            (need - 1) as u64
        }
        TH_GETCOMPUTERNAMEA | TH_GETCOMPUTERNAMEW => {
            let wide = id == TH_GETCOMPUTERNAMEW;
            let buf = arg(cpu, 0); let size_ptr = arg(cpu, 1);
            let name = "SIMORGH-PC";
            let need = if wide { name.encode_utf16().count() as u32 } else { name.len() as u32 };
            if size_ptr != 0 { cpu.mem.w32(size_ptr, need); }
            write_str(cpu, buf, name, wide);
            1
        }
        TH_GETUSERNAMEA | TH_GETUSERNAMEW => {
            let wide = id == TH_GETUSERNAMEW;
            let buf = arg(cpu, 0); let size_ptr = arg(cpu, 1);
            let name = "simorgh";
            let need = if wide { name.encode_utf16().count() as u32 } else { name.len() as u32 };
            if size_ptr != 0 { cpu.mem.w32(size_ptr, need); }
            write_str(cpu, buf, name, wide);
            1
        }
        TH_GETVERSION => 0x0000_000A, // Windows 10.0
        TH_FILETIMETOSYSTEMTIME => {
            let ft_ptr = arg(cpu, 0); let st = arg(cpu, 1);
            let ft = if ft_ptr != 0 { cpu.mem.r64(ft_ptr) } else { 0 };
            let s = ft_to_system(ft);
            if st != 0 { fill_systemtime(cpu, st, &s); }
            1
        }
        TH_SYSTEMTIMETOFILETIME => {
            let st = arg(cpu, 0); let ft_ptr = arg(cpu, 1);
            let mut s = [0u16; 8];
            if st != 0 { for i in 0..8 { s[i] = cpu.mem.r16(st + i as u64 * 2); } }
            let ft = system_to_ft(&s);
            if ft_ptr != 0 { cpu.mem.w64(ft_ptr, ft); }
            1
        }
        TH_FILETIMETOLOCALFILETIME => {
            let in_ptr = arg(cpu, 0); let out_ptr = arg(cpu, 1);
            let ft = if in_ptr != 0 { cpu.mem.r64(in_ptr) } else { 0 };
            if out_ptr != 0 { cpu.mem.w64(out_ptr, ft); }
            1
        }
        TH_GETLOCALTIME | TH_GETSYSTEMTIME => {
            let st = arg(cpu, 0);
            let s = now_systemtime();
            if st != 0 { fill_systemtime(cpu, st, &s); }
            0
        }
        TH_MULTIBYTETOWIDECHAR => {
            let src = arg(cpu, 2); let srclen = arg(cpu, 3) as i32;
            let dst = arg(cpu, 4); let dstlen = arg(cpu, 5) as usize;
            let bytes = if srclen < 0 {
                let mut v = Vec::new(); let mut a = src;
                for _ in 0..65536 { let c = cpu.mem.r8(a); if c == 0 { break; } v.push(c); a += 1; }
                v
            } else { cpu.mem.read(src, srclen as usize) };
            let s = String::from_utf8_lossy(&bytes).to_string();
            let units: Vec<u16> = if srclen < 0 { s.encode_utf16().chain(std::iter::once(0)).collect() } else { s.encode_utf16().collect() };
            if dst == 0 || dstlen == 0 { return units.len() as u64; }
            let n = units.len().min(dstlen);
            for i in 0..n { cpu.mem.w16(dst + i as u64 * 2, units[i]); }
            n as u64
        }
        TH_WIDECHARTOMULTIBYTE => {
            let src = arg(cpu, 2); let srclen = arg(cpu, 3) as i32;
            let dst = arg(cpu, 4); let dstlen = arg(cpu, 5) as usize;
            let mut units: Vec<u16> = Vec::new();
            if srclen < 0 {
                let mut a = src;
                for _ in 0..65536 { let c = cpu.mem.r16(a); if c == 0 { break; } units.push(c); a += 2; }
                units.push(0);
            } else {
                for i in 0..srclen as u64 { units.push(cpu.mem.r16(src + i * 2)); }
            }
            let s = String::from_utf16_lossy(&units);
            let bytes = s.as_bytes();
            if dst == 0 || dstlen == 0 { return bytes.len() as u64; }
            let n = bytes.len().min(dstlen);
            cpu.mem.write(dst, &bytes[..n]);
            n as u64
        }
        _ => 0,
    }
}

/// Execute a Win32 thunk. Returns the value placed in RAX.
/// Arguments are read via `arg`, which honors x64 register vs x86 stdcall
/// stack conventions transparently.
pub fn dispatch_thunk(cpu: &mut Cpu, id: u32) -> u64 {
    if cpu.profiling { *cpu.thunk_counts.entry(id).or_insert(0) += 1; }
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
        TH_HEAPALLOC => { let sz = arg(cpu, 2); let p = alloc(cpu, sz); cpu.heap_sizes.insert(p, sz); p },
        TH_HEAPFREE => { cpu.heap_sizes.remove(&arg(cpu, 2)); 1 },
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
        TH_CLOSEHANDLE => { let h = arg(cpu, 0); cpu.files.remove(&h); cpu.finds.remove(&h); 1 }
        TH_FINDFIRSTFILEA | TH_FINDFIRSTFILEW => {
            let wide = id == TH_FINDFIRSTFILEW;
            let pattern = read_guest_str(cpu, arg(cpu, 0), wide);
            let out = arg(cpu, 1);
            let host = map_guest_path(&pattern);
            let entries = crate::fs::enumerate(&host);
            if entries.is_empty() { cpu.last_error = 2; return u64::MAX; }
            let h = cpu.next_handle; cpu.next_handle += 1;
            write_find_data(cpu, &entries[0], out, wide);
            cpu.finds.insert(h, crate::fs::FindState { entries, idx: 1 });
            cpu.last_error = 0;
            h
        }
        TH_FINDNEXTFILEA | TH_FINDNEXTFILEW => {
            let wide = id == TH_FINDNEXTFILEW;
            let h = arg(cpu, 0); let out = arg(cpu, 1);
            let next = cpu.finds.get_mut(&h).and_then(|st| {
                if st.idx < st.entries.len() { let e = st.entries[st.idx].clone(); st.idx += 1; Some(e) } else { None }
            });
            match next {
                Some(e) => { write_find_data(cpu, &e, out, wide); 1 }
                None => { cpu.last_error = 18; 0 } // ERROR_NO_MORE_FILES
            }
        }
        TH_FINDCLOSE => { let h = arg(cpu, 0); cpu.finds.remove(&h); 1 }
        TH_CREATEDIRECTORYA | TH_CREATEDIRECTORYW => {
            let p = read_guest_str(cpu, arg(cpu, 0), id == TH_CREATEDIRECTORYW);
            let host = map_guest_path(&p);
            match std::fs::create_dir(&host) {
                Ok(_) => { cpu.last_error = 0; 1 }
                Err(_) => { cpu.last_error = if std::path::Path::new(&host).exists() { 183 } else { 3 }; 0 }
            }
        }
        TH_REMOVEDIRECTORYA | TH_REMOVEDIRECTORYW => {
            let p = read_guest_str(cpu, arg(cpu, 0), id == TH_REMOVEDIRECTORYW);
            let host = map_guest_path(&p);
            match std::fs::remove_dir(&host) { Ok(_) => 1, Err(_) => { cpu.last_error = 2; 0 } }
        }
        TH_DELETEFILEA | TH_DELETEFILEW => {
            let p = read_guest_str(cpu, arg(cpu, 0), id == TH_DELETEFILEW);
            let host = map_guest_path(&p);
            match std::fs::remove_file(&host) { Ok(_) => 1, Err(_) => { cpu.last_error = 2; 0 } }
        }
        TH_GETFILESIZEEX => {
            let h = arg(cpu, 0); let out = arg(cpu, 1);
            if let Some(f) = cpu.files.get(&h) {
                if let Ok(m) = f.metadata() { if out != 0 { cpu.mem.w64(out, m.len()); } return 1; }
            }
            cpu.last_error = 6; 0
        }
        TH_SETFILEPOINTEREX => {
            let h = arg(cpu, 0);
            let (dist, out, method) = if cpu.mode == 32 {
                let lo = arg(cpu, 1) as u32 as u64; let hi = arg(cpu, 2) as u32 as u64;
                (((lo | (hi << 32)) as i64), arg(cpu, 3), arg(cpu, 4))
            } else {
                (arg(cpu, 1) as i64, arg(cpu, 2), arg(cpu, 3))
            };
            if let Some(f) = cpu.files.get_mut(&h) {
                use std::io::Seek;
                let whence = match method {
                    1 => std::io::SeekFrom::Current(dist),
                    2 => std::io::SeekFrom::End(dist),
                    _ => std::io::SeekFrom::Start(dist.max(0) as u64),
                };
                if let Ok(pos) = f.seek(whence) { if out != 0 { cpu.mem.w64(out, pos); } return 1; }
            }
            cpu.last_error = 6; 0
        }
        TH_SETENDOFFILE => {
            let h = arg(cpu, 0);
            if let Some(f) = cpu.files.get_mut(&h) {
                use std::io::Seek;
                if let Ok(pos) = f.stream_position() { if f.set_len(pos).is_ok() { return 1; } }
            }
            cpu.last_error = 6; 0
        }
        TH_MOVEFILEA | TH_MOVEFILEW => {
            let wide = id == TH_MOVEFILEW;
            let from = read_guest_str(cpu, arg(cpu, 0), wide);
            let to = read_guest_str(cpu, arg(cpu, 1), wide);
            match std::fs::rename(map_guest_path(&from), map_guest_path(&to)) {
                Ok(_) => 1, Err(_) => { cpu.last_error = 2; 0 }
            }
        }
        TH_COPYFILEA | TH_COPYFILEW => {
            let wide = id == TH_COPYFILEW;
            let from = read_guest_str(cpu, arg(cpu, 0), wide);
            let to = read_guest_str(cpu, arg(cpu, 1), wide);
            let fail_if_exists = arg(cpu, 2) != 0;
            let dst = map_guest_path(&to);
            if fail_if_exists && std::path::Path::new(&dst).exists() { cpu.last_error = 80; return 0; }
            match std::fs::copy(map_guest_path(&from), &dst) {
                Ok(_) => 1, Err(_) => { cpu.last_error = 2; 0 }
            }
        }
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
        TH_CXXTHROWEXCEPTION => {
            let obj = arg(cpu, 0);
            let ti = arg(cpu, 1);
            let s = cpu.alloc_brk;
            cpu.mem.map(s, 0x1000);
            cpu.alloc_brk = s + 0x1000;
            if cpu.mode == 32 {
                cpu.mem.w32(s, crate::cxxeh::EH_MAGIC);
                cpu.mem.w32(s + 4, obj as u32);
                cpu.mem.w32(s + 8, ti as u32);
                crate::seh::raise(cpu, crate::cxxeh::CXX_EXCEPTION_CODE, 0, 3, s);
            } else {
                cpu.mem.w64(s, crate::cxxeh::EH_MAGIC as u64);
                cpu.mem.w64(s + 8, obj);
                cpu.mem.w64(s + 16, ti);
                cpu.mem.w64(s + 24, cpu.image_base);
                crate::seh::raise(cpu, crate::cxxeh::CXX_EXCEPTION_CODE, 0, 4, s);
            }
            0
        }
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
        // ---- stage 9: x64 table SEH / loader / resources ----
        TH_RTLLOOKUPFUNCTIONENTRY => {
            let pc = arg(cpu, 0);
            let base_out = arg(cpu, 1);
            match crate::unwind::lookup(cpu, pc) {
                Some((base, b, e, u)) => {
                    let p = alloc(cpu, 16);
                    cpu.mem.w32(p, b); cpu.mem.w32(p + 4, e); cpu.mem.w32(p + 8, u);
                    if base_out != 0 {
                        let sz = if cpu.mode == 32 { 4 } else { 8 };
                        cpu.mem.write_sz(base_out, sz, base);
                    }
                    p
                }
                None => 0,
            }
        }
        TH_RTLVIRTUALUNWIND => {
            // (HandlerType, ImageBase, ControlPc, FunctionEntry, Context,
            //  HandlerData*, EstablisherFrame*, ContextPointers*)
            let pc = arg(cpu, 2);
            let ctx = arg(cpu, 4);
            let hd_out = arg(cpu, 5);
            let ef_out = arg(cpu, 6);
            match crate::unwind::virtual_unwind(cpu, pc, ctx) {
                Some(st) => {
                    if hd_out != 0 { cpu.mem.w64(hd_out, st.handler_data); }
                    if ef_out != 0 { cpu.mem.w64(ef_out, st.establisher); }
                    st.handler
                }
                None => {
                    // Leaf function: pop the return address.
                    let rsp = cpu.mem.r64(ctx + crate::unwind::CTX_RSP);
                    let ret = cpu.mem.r64(rsp);
                    cpu.mem.w64(ctx + crate::unwind::CTX_RIP, ret);
                    cpu.mem.w64(ctx + crate::unwind::CTX_RSP, rsp + 8);
                    if ef_out != 0 { cpu.mem.w64(ef_out, rsp + 8); }
                    0
                }
            }
        }
        TH_RTLADDFUNCTIONTABLE => {
            let table = arg(cpu, 0);
            let count = arg(cpu, 1) as usize;
            let base = arg(cpu, 2);
            let mut entries = Vec::new();
            for i in 0..count.min(65536) {
                let e = table + i as u64 * 12;
                entries.push((cpu.mem.r32(e), cpu.mem.r32(e + 4), cpu.mem.r32(e + 8)));
            }
            cpu.func_tables.push(crate::unwind::FuncTable { base, entries, va: table });
            1
        }
        TH_RTLDELETEFUNCTIONTABLE => {
            let table = arg(cpu, 0);
            let before = cpu.func_tables.len();
            cpu.func_tables.retain(|t| t.va != table);
            (cpu.func_tables.len() < before) as u64
        }
        TH_RTLUNWINDEX => {
            let target_frame = arg(cpu, 0);
            let target_ip = arg(cpu, 1);
            let rec = arg(cpu, 2);
            let ret_val = arg(cpu, 3);
            let context = arg(cpu, 4);
            crate::unwind::unwind_ex(cpu, target_frame, target_ip, rec, ret_val, context);
            ret_val
        }
        TH_RTLRAISEEXCEPTION => {
            let rec = arg(cpu, 0);
            if cpu.mode == 32 {
                let code = cpu.mem.r32(rec);
                let flags = cpu.mem.r32(rec + 4);
                let nargs = cpu.mem.r32(rec + 16);
                crate::seh::raise(cpu, code, flags, nargs, if nargs > 0 { rec + 20 } else { 0 });
            } else {
                let s = alloc(cpu, 0x1000);
                crate::unwind::build_context64(cpu, s);
                // Exception address = the caller's return address.
                let ret = cpu.mem.r64(cpu.r[crate::cpu::RSP]);
                cpu.mem.w64(s + crate::unwind::CTX_RIP, ret);
                cpu.mem.w64(s + crate::unwind::CTX_RSP, cpu.r[crate::cpu::RSP] + 8);
                crate::unwind::dispatch(cpu, rec, s);
            }
            0
        }
        TH_RTLCAPTURECONTEXT => { crate::unwind::capture_context64(cpu, arg(cpu, 0)); 0 }
        TH_RTLRESTORECONTEXT => { crate::unwind::restore_context64(cpu, arg(cpu, 0)); 0 }
        TH_RTLPCFILEHEADER => {
            let pc = arg(cpu, 0);
            let out = arg(cpu, 1);
            let base = crate::ldr::pc_to_module(cpu, pc);
            if out != 0 {
                let sz = if cpu.mode == 32 { 4 } else { 8 };
                cpu.mem.write_sz(out, sz, base);
            }
            base
        }
        // Language handlers are emulated inside unwind::dispatch from their
        // SCOPE_TABLE / FuncInfo data; a direct call just continues the search.
        TH_C_SPECIFIC_HANDLER | TH_CXXFRAMEHANDLER3 | TH_CXXFRAMEHANDLER4 => 1,
        TH_FINDRESOURCEA | TH_FINDRESOURCEW => {
            let hmod = arg(cpu, 0);
            let wide = id == TH_FINDRESOURCEW;
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), wide);
            let ty = crate::rsrc::ResName::from_param(cpu, arg(cpu, 2), wide);
            crate::rsrc::find_handle(cpu, hmod, &ty, &name, 0)
        }
        TH_FINDRESOURCEEXA | TH_FINDRESOURCEEXW => {
            let hmod = arg(cpu, 0);
            let wide = id == TH_FINDRESOURCEEXW;
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), wide);
            let ty = crate::rsrc::ResName::from_param(cpu, arg(cpu, 2), wide);
            let lang = arg(cpu, 3) as u32;
            crate::rsrc::find_handle(cpu, hmod, &ty, &name, lang)
        }
        TH_LOADRESOURCE => {
            let hres = arg(cpu, 1);
            crate::rsrc::lock(cpu, hres); // map now; HGLOBAL = the HRSRC id
            hres
        }
        TH_LOCKRESOURCE => crate::rsrc::lock(cpu, arg(cpu, 0)),
        TH_SIZEOFRESOURCE => {
            let hres = arg(cpu, 1);
            cpu.resources.get(&hres).map(|r| r.size as u64).unwrap_or(0)
        }
        TH_FREERESOURCE => { let h = arg(cpu, 0); cpu.res_locks.remove(&h); 1 }
        TH_LOADSTRINGA | TH_LOADSTRINGW => {
            let hmod = arg(cpu, 0);
            let sid = arg(cpu, 1) as u32;
            let buf = arg(cpu, 2);
            let cap = arg(cpu, 3) as usize;
            let wide = id == TH_LOADSTRINGW;
            match crate::rsrc::load_string(cpu, hmod, sid) {
                Some(units) => {
                    if buf == 0 || cap == 0 { return units.len() as u64; }
                    if wide {
                        let n = units.len().min(cap.saturating_sub(1));
                        for i in 0..n { cpu.mem.w16(buf + i as u64 * 2, units[i]); }
                        cpu.mem.w16(buf + n as u64 * 2, 0);
                        n as u64
                    } else {
                        let text = String::from_utf16_lossy(&units);
                        let bytes = text.as_bytes();
                        let n = bytes.len().min(cap.saturating_sub(1));
                        cpu.mem.write(buf, &bytes[..n]);
                        cpu.mem.w8(buf + n as u64, 0);
                        n as u64
                    }
                }
                None => { cpu.last_error = 1814; 0 }
            }
        }
        TH_LOADICONW => {
            let hmod = arg(cpu, 0);
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), true);
            let h = crate::rsrc::load_icon(cpu, hmod, &name, 32);
            if h != 0 { h } else { 0x1_0000 + (arg(cpu, 1) & 0xFFFF) }
        }
        TH_LOADIMAGEA | TH_LOADIMAGEW => {
            let hmod = arg(cpu, 0);
            let wide = id == TH_LOADIMAGEW;
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), wide);
            let ty = arg(cpu, 2) as u32;
            let cx = arg(cpu, 3) as u32;
            match ty {
                0 => crate::rsrc::load_bitmap(cpu, hmod, &name), // IMAGE_BITMAP
                1 => { // IMAGE_ICON
                    let h = crate::rsrc::load_icon(cpu, hmod, &name, if cx == 0 { 32 } else { cx });
                    if h != 0 { h } else { 0x1_0000 + (arg(cpu, 1) & 0xFFFF) }
                }
                2 => 0x1_0000 + (arg(cpu, 1) & 0xFFFF), // IMAGE_CURSOR: stock
                _ => 0,
            }
        }
        TH_LOADBITMAPA | TH_LOADBITMAPW => {
            let hmod = arg(cpu, 0);
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), id == TH_LOADBITMAPW);
            crate::rsrc::load_bitmap(cpu, hmod, &name)
        }
        TH_LOADMENUA | TH_LOADMENUW => {
            let hmod = arg(cpu, 0);
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), id == TH_LOADMENUW);
            match crate::rsrc::find(cpu, hmod, &crate::rsrc::ResName::Id(crate::rsrc::RT_MENU), &name, 0) {
                Some(r) => {
                    let h = cpu.next_menu;
                    cpu.next_menu += 1;
                    cpu.res_menus.insert(h, r.module + r.data_rva as u64);
                    h
                }
                None => 0,
            }
        }
        TH_DESTROYMENU => { let h = arg(cpu, 0); cpu.res_menus.remove(&h); 1 }
        TH_GETFILEVERSIONINFOSIZEA | TH_GETFILEVERSIONINFOSIZEW => {
            let fname = read_guest_str(cpu, arg(cpu, 0), id == TH_GETFILEVERSIONINFOSIZEW);
            let handle_out = arg(cpu, 1);
            let hmod = version_module(cpu, &fname);
            match crate::rsrc::find(cpu, hmod, &crate::rsrc::ResName::Id(crate::rsrc::RT_VERSION),
                                    &crate::rsrc::ResName::Id(1), 0) {
                Some(r) => { if handle_out != 0 { cpu.mem.w32(handle_out, 0); } r.size as u64 }
                None => { cpu.last_error = 1813; 0 }
            }
        }
        TH_GETFILEVERSIONINFOA | TH_GETFILEVERSIONINFOW => {
            let fname = read_guest_str(cpu, arg(cpu, 0), id == TH_GETFILEVERSIONINFOW);
            let len = arg(cpu, 2) as u32;
            let buf = arg(cpu, 3);
            let hmod = version_module(cpu, &fname);
            if crate::rsrc::version_info(cpu, hmod, buf, len) > 0 { 1 } else { 0 }
        }
        TH_VERQUERYVALUEA | TH_VERQUERYVALUEW => {
            let block = arg(cpu, 0);
            let query = read_guest_str(cpu, arg(cpu, 1), id == TH_VERQUERYVALUEW);
            let ptr_out = arg(cpu, 2);
            let len_out = arg(cpu, 3);
            match crate::rsrc::ver_query(cpu, block, &query) {
                Some(crate::rsrc::VerValue::Ptr(a, len)) => {
                    let sz = if cpu.mode == 32 { 4 } else { 8 };
                    if ptr_out != 0 { cpu.mem.write_sz(ptr_out, sz, a); }
                    if len_out != 0 {
                        // String values report characters; binary reports bytes.
                        let n = if query.to_lowercase().contains("stringfileinfo") { len / 2 } else { len };
                        cpu.mem.w32(len_out, n);
                    }
                    1
                }
                None => 0,
            }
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
        TH_CREATEDXGIFACTORY | TH_CREATEDXGIFACTORY1 => crate::dxgi::create_dxgi_factory(cpu),
        TH_CREATEDXGIFACTORY2 => crate::dxgi::create_dxgi_factory2(cpu),
        TH_DXGIDECLAREADAPTERREMOVAL => 0,
        TH_DXGIGETDEBUGINTERFACE1 => { crate::ddraw::wptr(cpu, arg(cpu, 2), 0); 0x8000_4002 }
        TH_D3D11CREATEDEVICE => crate::d3d11::d3d11_create_device(cpu),
        TH_D3D11CREATEDEVICEANDSWAPCHAIN => crate::d3d11::d3d11_create_device_and_swapchain(cpu),
        TH_D3D11ON12CREATEDEVICE => { log_unimplemented(cpu, "d3d11", "D3D11On12CreateDevice"); 0x8000_4001 }
        id if id >= TH_D3DCOMPILE && id <= TH_D3DDISASSEMBLE => crate::d3dcompiler::dispatch(cpu, id),
        id if id >= crate::vulkan::VK_TH_BASE
            && id < crate::vulkan::VK_TH_BASE + crate::vulkan::EXPORTS.len() as u32 =>
            crate::vulkan::dispatch(cpu, id - crate::vulkan::VK_TH_BASE),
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
        // stage 8 routing
        id if id >= TH_REGOPENKEYEXA && id <= TH_REGFLUSHKEY => crate::registry::dispatch(cpu, id),
        id if id >= TH_COINITIALIZE && id <= TH_OLEUNINITIALIZE => crate::com::dispatch(cpu, id),
        id if id >= TH_SHGETFOLDERPATHA && id <= TH_PATHFILEEXISTSW => crate::shell::dispatch(cpu, id),
        id if id >= TH_CREATEFILEMAPPINGA && id <= TH_WIDECHARTOMULTIBYTE => dispatch_sys(cpu, id),
        // stage 9: x64 SEH / loader / resources
        id if id >= TH_RTLLOOKUPFUNCTIONENTRY && id <= TH_VERQUERYVALUEW => dispatch_sys(cpu, id),
        id if id >= TH_SYSTEMPARAMETERSINFOA && id <= TH_POSTMESSAGEW => crate::window::dispatch(cpu, id),
        id if id >= TH_CREATEFONTA && id <= TH_TEXTOUTW => crate::gdi::dispatch(cpu, id),
        id if id >= crate::com::COMC_BASE && id < crate::com::COMC_BASE + 100 => crate::com::dispatch_comc(cpu, id),
        id if id >= crate::input::COMI_BASE && id < crate::input::COMI_BASE + 200 => crate::input::dispatch_comi(cpu, id),
        id if id >= crate::audio::COMA_BASE && id < crate::audio::COMA_BASE + 700 => crate::audio::dispatch_coma(cpu, id),
        id if id >= crate::audio::COMW_BASE && id < crate::audio::COMW_BASE + 700 => crate::audio::dispatch_comw(cpu, id),
        id if id >= crate::ddraw::COM_BASE && id < crate::ddraw::COM_BASE + 600 => crate::ddraw::dispatch_com(cpu, id),
        id if id >= crate::d3d9::COM9_BASE && id < crate::d3d9::COM9_BASE + 1400 => crate::d3d9::dispatch_com9(cpu, id),
        id if id >= crate::dxgi::COMX_BASE && id < crate::dxgi::COMX_BASE + 500 => crate::dxgi::dispatch_comx(cpu, id),
        id if id >= crate::d3d11::COM11_BASE
            && id < crate::d3d11::COM11_BASE + crate::d3d11::K_COUNT * crate::d3d11::COM11_STRIDE =>
            crate::d3d11::dispatch_com11(cpu, id),
        id if id >= crate::d3dcompiler::BLOB_RANGE.0 && id < crate::d3dcompiler::BLOB_RANGE.1 =>
            crate::d3dcompiler::dispatch_blob(cpu, id),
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

    // ---- stage 8: kernel32 extensions (mode32 stdcall helper) ----
    fn sys_cpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32; c.r[RSP] = 0x80000;
        register_builtins(&mut c);
        c
    }
    fn scall(c: &mut Cpu, id: u32, args: &[u64]) -> u64 {
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + i as u64 * 4, v as u32); }
        dispatch_thunk(c, id)
    }

    #[test]
    fn filesystem_find_create_delete_copy_move() {
        let dir = std::env::temp_dir().join(format!("simorgh_winfs_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(dir.join("b.txt"), b"BB").unwrap();
        let mut c = sys_cpu();
        // FindFirstFileA("Z:\dir\*.txt", 0x5000)
        let pat = format!("Z:\\{}\\*.txt", dir.display());
        c.mem.write(0x4000, pat.as_bytes()); c.mem.w8(0x4000 + pat.len() as u64, 0);
        let h = scall(&mut c, TH_FINDFIRSTFILEA, &[0x4000, 0x5000]);
        assert!(h != u64::MAX && h != 0);
        let mut names = Vec::new();
        // first entry name at 0x5000+44
        let read_name = |c: &Cpu| -> String {
            let mut v = Vec::new();
            for k in 0..260u64 { let b = c.mem.load8(0x5000 + 44 + k); if b == 0 { break; } v.push(b); }
            String::from_utf8_lossy(&v).to_string()
        };
        names.push(read_name(&c));
        loop {
            let r = scall(&mut c, TH_FINDNEXTFILEA, &[h, 0x5000]);
            if r == 0 { assert_eq!(c.last_error, 18); break; }
            names.push(read_name(&c));
            if names.len() > 10 { break; }
        }
        assert_eq!(names, vec!["a.txt", "b.txt"]);
        assert_eq!(scall(&mut c, TH_FINDCLOSE, &[h]), 1);
        // CreateDirectoryA / RemoveDirectoryA
        let sub = format!("Z:\\{}\\sub", dir.display());
        c.mem.write(0x4200, sub.as_bytes()); c.mem.w8(0x4200 + sub.len() as u64, 0);
        assert_eq!(scall(&mut c, TH_CREATEDIRECTORYA, &[0x4200, 0]), 1);
        assert!(dir.join("sub").is_dir());
        assert_eq!(scall(&mut c, TH_CREATEDIRECTORYA, &[0x4200, 0]), 0); // already exists
        assert_eq!(c.last_error, 183);
        assert_eq!(scall(&mut c, TH_REMOVEDIRECTORYA, &[0x4200]), 1);
        // CopyFileA(a.txt -> c.txt), MoveFileA(c.txt -> d.txt), DeleteFileA(d.txt)
        let src = format!("Z:\\{}\\a.txt", dir.display());
        let dst = format!("Z:\\{}\\c.txt", dir.display());
        let dst2 = format!("Z:\\{}\\d.txt", dir.display());
        c.mem.write(0x4300, src.as_bytes()); c.mem.w8(0x4300 + src.len() as u64, 0);
        c.mem.write(0x4400, dst.as_bytes()); c.mem.w8(0x4400 + dst.len() as u64, 0);
        c.mem.write(0x4500, dst2.as_bytes()); c.mem.w8(0x4500 + dst2.len() as u64, 0);
        assert_eq!(scall(&mut c, TH_COPYFILEA, &[0x4300, 0x4400, 0]), 1);
        assert_eq!(std::fs::read(dir.join("c.txt")).unwrap(), b"AAAA");
        assert_eq!(scall(&mut c, TH_MOVEFILEA, &[0x4400, 0x4500]), 1);
        assert!(!dir.join("c.txt").exists() && dir.join("d.txt").exists());
        assert_eq!(scall(&mut c, TH_DELETEFILEA, &[0x4500]), 1);
        assert!(!dir.join("d.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filesystem_sizeex_pointerex_endoffile() {
        let path = temp_path("sizeex");
        std::fs::write(&path, b"0123456789").unwrap();
        let mut c = sys_cpu();
        let gp = format!("Z:\\{}", path.display());
        c.mem.write(0x4000, gp.as_bytes()); c.mem.w8(0x4000 + gp.len() as u64, 0);
        let h = scall(&mut c, TH_CREATEFILEA, &[0x4000, 0xC000_0000, 0, 0, 3, 0, 0]);
        assert!(h != u64::MAX);
        // GetFileSizeEx -> 10
        assert_eq!(scall(&mut c, TH_GETFILESIZEEX, &[h, 0x5000]), 1);
        assert_eq!(c.mem.r64(0x5000), 10);
        // SetFilePointerEx(h, dist=4 (lo,hi), &newpos, FILE_BEGIN=0) -> 4
        assert_eq!(scall(&mut c, TH_SETFILEPOINTEREX, &[h, 4, 0, 0x5100, 0]), 1);
        assert_eq!(c.mem.r64(0x5100), 4);
        // SetEndOfFile truncates to current position (4)
        assert_eq!(scall(&mut c, TH_SETENDOFFILE, &[h]), 1);
        assert_eq!(scall(&mut c, TH_GETFILESIZEEX, &[h, 0x5000]), 1);
        assert_eq!(c.mem.r64(0x5000), 4);
        scall(&mut c, TH_CLOSEHANDLE, &[h]);
        assert_eq!(std::fs::read(&path).unwrap(), b"0123");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn filemapping_roundtrip() {
        let path = temp_path("map");
        std::fs::write(&path, b"MAPDATA-0123456789").unwrap();
        let mut c = sys_cpu();
        let gp = format!("Z:\\{}", path.display());
        c.mem.write(0x4000, gp.as_bytes()); c.mem.w8(0x4000 + gp.len() as u64, 0);
        // CreateFileA(path, GENERIC_READ|WRITE, 0,0, OPEN_EXISTING=3, 0,0)
        let h = scall(&mut c, TH_CREATEFILEA, &[0x4000, 0xC000_0000, 0, 0, 3, 0, 0]);
        assert!(h != u64::MAX);
        // CreateFileMappingA(h, 0, PAGE_READWRITE=4, 0, 0, name)
        c.mem.write(0x4100, b"mymap\0");
        let hm = scall(&mut c, TH_CREATEFILEMAPPINGA, &[h, 0, 4, 0, 0, 0x4100]);
        assert!(hm != 0);
        // MapViewOfFile(hm, FILE_MAP_WRITE=2, 0,0,0)
        let view = scall(&mut c, TH_MAPVIEWOFFILE, &[hm, 2, 0, 0, 0]);
        assert!(view != 0);
        assert_eq!(&c.mem.read(view, 7), b"MAPDATA");
        // modify + flush + verify host file changed
        c.mem.write(view, b"XYZ");
        assert_eq!(scall(&mut c, TH_FLUSHVIEWOFFILE, &[view, 3]), 1);
        let host = std::fs::read(&path).unwrap();
        assert_eq!(&host[..3], b"XYZ");
        assert_eq!(scall(&mut c, TH_UNMAPVIEWOFFILE, &[view]), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn heap_realloc_size() {
        let mut c = sys_cpu();
        let p = scall(&mut c, TH_HEAPALLOC, &[FAKE_HEAP, 0, 32]);
        assert!(p != 0);
        c.mem.w32(p, 0xCAFE_BABE);
        assert_eq!(scall(&mut c, TH_HEAPSIZE, &[FAKE_HEAP, 0, p]), 32);
        let p2 = scall(&mut c, TH_HEAPREALLOC, &[FAKE_HEAP, 0, p, 64]);
        assert!(p2 != 0);
        assert_eq!(c.mem.r32(p2), 0xCAFE_BABE);
        assert_eq!(scall(&mut c, TH_HEAPSIZE, &[FAKE_HEAP, 0, p2]), 64);
        assert_eq!(scall(&mut c, TH_HEAPFREE, &[FAKE_HEAP, 0, p2]), 1);
        let hc = scall(&mut c, TH_HEAPCREATE, &[0, 0, 0]);
        assert!(hc != 0);
        assert_eq!(scall(&mut c, TH_HEAPDESTROY, &[hc]), 1);
    }

    #[test]
    fn env_var_and_strings() {
        let mut c = sys_cpu();
        c.mem.write(0x4000, b"OS\0");
        let n = scall(&mut c, TH_GETENVIRONMENTVARIABLEA, &[0x4000, 0x5000, 64]);
        assert_eq!(n, 10); // "Windows_NT"
        assert_eq!(&c.mem.read(0x5000, 10), b"Windows_NT");
        // set a custom var
        c.mem.write(0x4100, b"SIMORGH_VAR\0");
        c.mem.write(0x4200, b"hello\0");
        assert_eq!(scall(&mut c, TH_SETENVIRONMENTVARIABLEA, &[0x4100, 0x4200]), 1);
        let n = scall(&mut c, TH_GETENVIRONMENTVARIABLEA, &[0x4100, 0x5100, 64]);
        assert_eq!(n, 5);
        assert_eq!(&c.mem.read(0x5100, 5), b"hello");
        // env block contains OS=Windows_NT
        let blk = scall(&mut c, TH_GETENVIRONMENTSTRINGSA, &[]);
        assert!(blk != 0);
        let data = c.mem.read(blk, 4096);
        let s = String::from_utf8_lossy(&data);
        assert!(s.contains("OS=Windows_NT"));
    }

    #[test]
    fn file_attrs_and_computer_name() {
        let path = temp_path("attr");
        std::fs::write(&path, b"data").unwrap();
        let mut c = sys_cpu();
        let gp = format!("Z:\\{}", path.display());
        c.mem.write(0x4000, gp.as_bytes()); c.mem.w8(0x4000 + gp.len() as u64, 0);
        assert_eq!(scall(&mut c, TH_GETFILEATTRIBUTESA, &[0x4000]), 0x80); // NORMAL
        // GetFileAttributesExA fills size
        let r = scall(&mut c, TH_GETFILEATTRIBUTESEXA, &[0x4000, 0, 0x6000]);
        assert_eq!(r, 1);
        assert_eq!(c.mem.r32(0x6000 + 32), 4); // size low
        // computer name
        c.mem.w32(0x6100, 64);
        assert_eq!(scall(&mut c, TH_GETCOMPUTERNAMEA, &[0x6200, 0x6100]), 1);
        assert_eq!(&c.mem.read(0x6200, 9), b"SIMORGH-P");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn time_conversion_roundtrip() {
        let mut c = sys_cpu();
        // 2020-01-01 00:00:00 UTC -> FILETIME
        let st: [u16; 8] = [2020, 1, 3, 1, 0, 0, 0, 0]; // year,month,dow,day,...
        for i in 0..8 { c.mem.w16(0x4000 + i as u64 * 2, st[i]); }
        assert_eq!(scall(&mut c, TH_SYSTEMTIMETOFILETIME, &[0x4000, 0x5000]), 1);
        let ft = c.mem.r64(0x5000);
        // known FILETIME for 2020-01-01 = 132223104000000000
        assert_eq!(ft, 132223104000000000);
        // back to system time
        assert_eq!(scall(&mut c, TH_FILETIMETOSYSTEMTIME, &[0x5000, 0x6000]), 1);
        assert_eq!(c.mem.r16(0x6000), 2020);
        assert_eq!(c.mem.r16(0x6002), 1);
        assert_eq!(c.mem.r16(0x6006), 1);
    }

    #[test]
    fn multibyte_widechar_roundtrip() {
        let mut c = sys_cpu();
        c.mem.write(0x4000, b"Hi!");
        // MultiByteToWideChar(CP_UTF8=65001, 0, src, 3, dst, 16)
        let n = scall(&mut c, TH_MULTIBYTETOWIDECHAR, &[65001, 0, 0x4000, 3, 0x5000, 16]);
        assert_eq!(n, 3);
        assert_eq!(c.mem.r16(0x5000), 'H' as u16);
        // WideCharToMultiByte back
        let n = scall(&mut c, TH_WIDECHARTOMULTIBYTE, &[65001, 0, 0x5000, 3, 0x6000, 16, 0, 0]);
        assert_eq!(n, 3);
        assert_eq!(&c.mem.read(0x6000, 3), b"Hi!");
    }
}

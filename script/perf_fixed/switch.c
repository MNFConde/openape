#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <evntrace.h>
#include <evntcons.h>
#include <tlhelp32.h>
#include <stdio.h>
#include <stdint.h>
#include <objbase.h>
#define CAP (1<<22)
#define LANES 64
static DWORD owner[CAP],current[LANES],last[LANES],target[5];
static LONGLONG lo,hi,since[LANES],ticks[5],first[LANES],end[LANES],bycpu[5][LANES];
static ULONGLONG count[5],sw,discont,badtid,wrong,life;
static const GUID th={0x3d6fa8d1,0xfe05,0x11d0,{0x9d,0xda,0x00,0xc0,0x4f,0xd7,0xba,0x7c}};
static void note(int cpu,LONGLONG t){
 LONGLONG a=since[cpu]>lo?since[cpu]:lo,b=t<hi?t:hi;
 if(a>=b||!current[cpu])return;
 for(int i=0;i<5;i++)if(current[cpu]==target[i]){ticks[i]+=b-a;count[i]++;bycpu[i][cpu]+=b-a;}
}
static void WINAPI consume(PEVENT_RECORD r){
 if(!IsEqualGUID(&r->EventHeader.ProviderId,&th) || r->UserDataLength<8)return;
 DWORD *v=r->UserData;int op=r->EventHeader.EventDescriptor.Opcode;
 LONGLONG t=r->EventHeader.TimeStamp.QuadPart;
 if(op==1||op==3){if(v[1]>=CAP)badtid++;else owner[v[1]]=v[0];life++;return;}
 if(op!=36)return;
 int cpu=r->BufferContext.ProcessorNumber;
 if(cpu>=LANES||v[0]>=CAP||v[1]>=CAP){badtid++;return;}
 if(since[cpu]){
  if(t>lo&&since[cpu]<hi&&last[cpu]!=v[1])discont++;
  if(t<since[cpu])wrong++;
  note(cpu,t);
 } else first[cpu]=t;
 current[cpu]=owner[v[0]];last[cpu]=v[0];since[cpu]=t;end[cpu]=t;sw++;
}
static void capture_ids(void){
 HANDLE s=CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD,0);
 THREADENTRY32 e={.dwSize=sizeof(e)};
 if(Thread32First(s,&e))do{if(e.th32ThreadID<CAP)owner[e.th32ThreadID]=e.th32OwnerProcessID;}while(Thread32Next(s,&e));
 CloseHandle(s);
}
int wmain(int argc,wchar_t **argv){
 if(argc!=2)return 2;
 wchar_t name[96];swprintf(name,96,L"OpenAPE-P10-%lu",GetCurrentProcessId());
 struct {EVENT_TRACE_PROPERTIES p;wchar_t n[128],path[1024];} cfg={0};
 EVENT_TRACE_PROPERTIES *p=&cfg.p;
 p->Wnode.BufferSize=sizeof(cfg);p->Wnode.Flags=WNODE_FLAG_TRACED_GUID;
 if(CoCreateGuid(&p->Wnode.Guid)!=S_OK)return 2;
 p->Wnode.ClientContext=1;
 p->BufferSize=128;p->MinimumBuffers=48;p->MaximumBuffers=160;
 p->LogFileMode=EVENT_TRACE_SYSTEM_LOGGER_MODE|EVENT_TRACE_FILE_MODE_SEQUENTIAL;
 p->MaximumFileSize=512;
 p->EnableFlags=EVENT_TRACE_FLAG_CSWITCH|EVENT_TRACE_FLAG_THREAD;
 p->LoggerNameOffset=sizeof(*p);p->LogFileNameOffset=sizeof(*p)+sizeof(cfg.n);
 if(wcslen(argv[1])>=1024)return 2;
 wcscpy(cfg.path,argv[1]);TRACEHANDLE session=0;
 ULONG rc=StartTraceW(&session,name,p);
 if(rc){fprintf(stderr,"start failed %lu\n",rc);return 3;}
 capture_ids();
 LARGE_INTEGER freq;QueryPerformanceFrequency(&freq);
 printf("READY %lld\n",freq.QuadPart);fflush(stdout);
 char line[512]={0};
 int valid=fgets(line,sizeof(line),stdin)!=NULL;
 rc=ControlTraceW(session,NULL,p,EVENT_TRACE_CONTROL_STOP);
 if(rc){fprintf(stderr,"stop failed %lu\n",rc);return 4;}
 if(!valid||sscanf(line,"%lld %lld %lu %lu %lu %lu %lu",&lo,&hi,&target[0],&target[1],&target[2],&target[3],&target[4])!=7 ||hi<=lo)return 5;
 EVENT_TRACE_LOGFILEW log={0};log.LogFileName=argv[1];
 log.ProcessTraceMode=PROCESS_TRACE_MODE_EVENT_RECORD|PROCESS_TRACE_MODE_RAW_TIMESTAMP;
 log.EventRecordCallback=consume;
 TRACEHANDLE handle=OpenTraceW(&log);
 if(handle==INVALID_PROCESSTRACE_HANDLE){fprintf(stderr,"open failed %lu\n",GetLastError());return 6;}
 rc=ProcessTrace(&handle,1,NULL,NULL);CloseTrace(handle);
 if(rc){fprintf(stderr,"read failed %lu\n",rc);return 7;}
 for(int j=0;j<LANES;j++)if(since[j])note(j,hi);
 printf("{\"freq\":%lld,\"qpc_start\":%lld,\"qpc_stop\":%lld,\"switches\":%llu,\"thread_events\":%llu,\"discontinuity\":%llu,\"invalid_tid\":%llu,\"out_of_order\":%llu,\"events_lost\":%lu,\"buffers_lost\":%lu,\"roles\":[",freq.QuadPart,lo,hi,sw,life,discont,badtid,wrong,p->EventsLost,p->LogBuffersLost);
 for(int i=0;i<5;i++){
  printf("%s{\"pid\":%lu,\"ticks\":%lld,\"slices\":%llu,\"by_cpu\":{",i?",":"",target[i],ticks[i],count[i]);
  int n=0;for(int cpu=0;cpu<LANES;cpu++)if(bycpu[i][cpu])printf("%s\"%d\":%lld",n++?",":"",cpu,bycpu[i][cpu]);
  printf("}}");
 }
 printf("],\"covered\":[");int n=0;
 for(int j=0;j<LANES;j++)if(first[j]&&first[j]<lo&&end[j]>hi)printf("%s%d",n++?",":"",j);
 printf("]}\n");return 0;
}

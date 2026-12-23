/* ----------------------------------------------------------------------------
Horizon OS (Nintendo Switch homebrew: libnx and devkitA64's newlib). Written for the Switch port of
Horizon (horizon-port/patches/libmimalloc-sys), under mimalloc's MIT license. Included by
`src/prim/prim.c` when `MI_HORIZON` is defined (the patched build.rs defines it for
target_os = "horizon").

An application gets one heap at launch (svcSetHeapSize), backed by physical memory: there is no
mmap, no paging and no way to reserve address space without memory behind it. So mimalloc takes
its arenas from newlib's malloc in large aligned pieces (64 MiB at a time, MI_DEFAULT_ARENA_RESERVE
from build.rs): newlib sees a handful of big allocations instead of every small one, and an arena
mimalloc lets go of goes back to it whole. Commit, decommit, reset and protect have nothing to do.
-----------------------------------------------------------------------------*/

// This file is included in `src/prim/prim.c`

#include "mimalloc.h"
#include "mimalloc/internal.h"
#include "mimalloc/prim.h"

#include <errno.h>
#include <malloc.h>   // memalign
#include <pthread.h>  // keys, to hear of a thread's end
#include <stdio.h>    // fputs
#include <stdlib.h>   // free, getenv
#include <time.h>     // clock_gettime

// libnx (switch/kernel/random.h, switch/kernel/svc.h); declared here so the build needs no libnx headers.
void randomGet(void* buf, size_t len);
void svcSleepThread(int64_t nano);

//---------------------------------------------
// Initialize
//---------------------------------------------

void _mi_prim_mem_init( mi_os_mem_config_t* config ) {
  config->page_size = 4*MI_KiB;
  config->large_page_size = 0;
  config->alloc_granularity = 4*MI_KiB;
  config->physical_memory_in_kib = 4*MI_MiB;  // the console's 4 GiB
  // An application's address space is 39 bits, which also sizes mimalloc's page map: one byte
  // per 64 KiB slice, 8 MiB, allocated whole at the start as nothing here can be reserved.
  config->virtual_address_bits = 39;
  config->has_overcommit = false;
  config->has_partial_free = false;
  config->has_virtual_reserve = false;
  config->has_transparent_huge_pages = false;
}

//---------------------------------------------
// Allocation and free: newlib's heap, in large pieces
//---------------------------------------------

// Blocks come from memalign whole and go back whole (no partial free): `addr` is always one
// `_mi_prim_alloc` returned.
int _mi_prim_free(void* addr, size_t size ) {
  MI_UNUSED(size);
  free(addr);
  return 0;
}

int _mi_prim_alloc(void* hint_addr, size_t size, size_t try_alignment, bool commit, bool allow_large, bool* is_large, bool* is_zero, void** addr) {
  MI_UNUSED(hint_addr); MI_UNUSED(commit); MI_UNUSED(allow_large);
  *is_large = false;
  *is_zero = false;
  const size_t alignment = (try_alignment > MI_INTPTR_SIZE ? try_alignment : MI_INTPTR_SIZE);
  *addr = memalign(alignment, size);
  return (*addr != NULL ? 0 : ENOMEM);
}

//---------------------------------------------
// Commit/Reset/Protect: the heap is always backed
//---------------------------------------------

int _mi_prim_commit(void* addr, size_t size, bool* is_zero) {
  MI_UNUSED(addr); MI_UNUSED(size);
  *is_zero = false;
  return 0;
}

int _mi_prim_decommit(void* addr, size_t size, bool* needs_recommit) {
  MI_UNUSED(addr); MI_UNUSED(size);
  *needs_recommit = false;
  return 0;
}

int _mi_prim_reset(void* addr, size_t size) {
  MI_UNUSED(addr); MI_UNUSED(size);
  return 0;
}

int _mi_prim_reuse(void* addr, size_t size) {
  MI_UNUSED(addr); MI_UNUSED(size);
  return 0;
}

int _mi_prim_protect(void* addr, size_t size, bool protect) {
  MI_UNUSED(addr); MI_UNUSED(size); MI_UNUSED(protect);
  return 0;
}

//---------------------------------------------
// Huge pages and NUMA nodes
//---------------------------------------------

int _mi_prim_alloc_huge_os_pages(void* hint_addr, size_t size, int numa_node, bool* is_zero, void** addr) {
  MI_UNUSED(hint_addr); MI_UNUSED(size); MI_UNUSED(numa_node);
  *is_zero = true;
  *addr = NULL;
  return ENOSYS;
}

size_t _mi_prim_numa_node(void) {
  return 0;
}

size_t _mi_prim_numa_node_count(void) {
  return 1;
}

//----------------------------------------------------------------
// Clock: libnx's CLOCK_MONOTONIC (the system tick)
//----------------------------------------------------------------

mi_msecs_t _mi_prim_clock_now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return ((mi_msecs_t)t.tv_sec * 1000) + ((mi_msecs_t)t.tv_nsec / 1000000);
}

//----------------------------------------------------------------
// Process info
//----------------------------------------------------------------

void _mi_prim_process_info(mi_process_info_t* pinfo)
{
  // use defaults
  MI_UNUSED(pinfo);
}

//----------------------------------------------------------------
// Output
//----------------------------------------------------------------

void _mi_prim_out_stderr( const char* msg ) {
  fputs(msg,stderr);
}

//----------------------------------------------------------------
// Environment
//----------------------------------------------------------------

bool _mi_prim_getenv(const char* name, char* result, size_t result_size) {
  // cannot call getenv() when still initializing the C runtime.
  if (_mi_preloading()) return false;
  const char* s = getenv(name);
  if (s == NULL) {
    // we check the upper case name too.
    char buf[64+1];
    size_t len = _mi_strnlen(name,sizeof(buf)-1);
    for (size_t i = 0; i < len; i++) {
      buf[i] = _mi_toupper(name[i]);
    }
    buf[len] = 0;
    s = getenv(buf);
  }
  if (s == NULL || _mi_strnlen(s,result_size) >= result_size)  return false;
  _mi_strlcpy(result, s, result_size);
  return true;
}

//----------------------------------------------------------------
// Random: the kernel's (svcGetInfo's random entropy, through libnx)
//----------------------------------------------------------------

bool _mi_prim_random_buf(void* buf, size_t buf_len) {
  randomGet(buf, buf_len);
  return true;
}

//----------------------------------------------------------------
// Thread init/done: a pthread key's destructor, which libnx runs as a thread exits
//----------------------------------------------------------------

static pthread_key_t mi_horizon_theap_key = (pthread_key_t)(-1);

static void mi_horizon_thread_done(void* value) {
  if (value!=NULL) {
    _mi_thread_done((mi_theap_t*)value);
  }
}

void _mi_prim_thread_init_auto_done(void) {
  mi_assert_internal(mi_horizon_theap_key == (pthread_key_t)(-1));
  pthread_key_create(&mi_horizon_theap_key, &mi_horizon_thread_done);
}

void _mi_prim_thread_done_auto_done(void) {
  if (mi_horizon_theap_key != (pthread_key_t)(-1)) {
    pthread_key_delete(mi_horizon_theap_key);
  }
}

void _mi_prim_thread_associate_default_theap(mi_theap_t* theap) {
  if (mi_horizon_theap_key != (pthread_key_t)(-1)) {
    pthread_setspecific(mi_horizon_theap_key, theap);
  }
}

bool _mi_prim_thread_is_in_threadpool(void) {
  return false;
}

void _mi_prim_thread_yield(void) {
  svcSleepThread(0);
}

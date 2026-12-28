/* A virtual NVIDIA card: stands in for nvml.dll on a cloud test machine.
 *
 * It has the same functions and memory layout as the real library, so the real
 * ThermCheck.exe can't tell the difference. Never install this on a computer
 * with an NVIDIA card. run.py refuses to work outside GitHub Actions.
 *
 * Each test gives its card a folder (environment variable VGPU_DIR):
 *   card.txt   what the card is and how it misbehaves; may change while running
 *   state.txt  "<curve shift> <speed cap, 0 = none>", kept even if a process dies
 *   log.txt    every change made to the card, in order
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

#define API __declspec(dllexport)
enum { OK = 0, INVALID = 2, UNSUPPORTED = 3, NO_PERMISSION = 4, NOT_FOUND = 6, GPU_LOST = 15, VERSION = 25, UNKNOWN = 999 };

typedef struct { unsigned version, type, pstate; int offset, min, max; } ClockOffset;

static struct {
    int offsets, caps, min, max, clock, temp;
    int margin;   /* the driver restarts when the curve is shifted further than this */
    int badzero;  /* the first N attempts to return to factory settings fail */
    char mode[32];
} card = { 1, 1, -1000, 1000, 3105, 60, 9999, 0, "ok" };

static int device; /* its address is the device handle */

static FILE *open_file(const char *name, const char *how) {
    char path[1024];
    snprintf(path, sizeof path, "%s\\%s", getenv("VGPU_DIR") ? getenv("VGPU_DIR") : ".", name);
    for (int i = 0; i < 50; i++) { /* the test may be replacing the file */
        FILE *f = fopen(path, how);
        if (f) return f;
        Sleep(2);
    }
    return NULL;
}

static void log_line(const char *what, int value) {
    FILE *f = open_file("log.txt", "a");
    if (f) { fprintf(f, "%s %d\n", what, value); fclose(f); }
}

static void state(int *shift, int *cap) {
    *shift = *cap = 0;
    FILE *f = open_file("state.txt", "r");
    if (f) { if (fscanf(f, "%d %d", shift, cap) != 2) *shift = *cap = 0; fclose(f); }
}

static void set_state(int shift, int cap) {
    FILE *f = open_file("state.txt", "w");
    if (f) { fprintf(f, "%d %d", shift, cap); fclose(f); }
}

/* Reads the card's current behaviour. Every call except init starts here. */
static int enter(void *dev) {
    FILE *f = open_file("card.txt", "r");
    char key[32], value[32];
    while (f && fscanf(f, "%31s %31s", key, value) == 2) {
        int n = atoi(value);
        if (!strcmp(key, "offsets")) card.offsets = n;
        else if (!strcmp(key, "caps")) card.caps = n;
        else if (!strcmp(key, "min")) card.min = n;
        else if (!strcmp(key, "max")) card.max = n;
        else if (!strcmp(key, "clock")) card.clock = n;
        else if (!strcmp(key, "temp")) card.temp = n;
        else if (!strcmp(key, "margin")) card.margin = n;
        else if (!strcmp(key, "badzero")) card.badzero = n;
        else if (!strcmp(key, "mode")) strcpy(card.mode, value);
    }
    if (f) fclose(f);
    if (dev != &device) { log_line("BAD_HANDLE", 0); return INVALID; }
    if (!strcmp(card.mode, "lost")) return GPU_LOST;
    if (!strcmp(card.mode, "crash")) { volatile int *p = NULL; *p = 1; }
    if (!strcmp(card.mode, "hang")) Sleep(INFINITE);
    return OK;
}

API int nvmlInit_v2(void) { return OK; }
API int nvmlShutdown(void) { return OK; }

API int nvmlDeviceGetHandleByIndex_v2(unsigned index, void **dev) {
    if (index != 0) return NOT_FOUND;
    *dev = &device;
    return OK;
}

API int nvmlDeviceGetTemperature(void *dev, unsigned sensor, unsigned *temp) {
    int r = enter(dev);
    if (r) return r;
    if (sensor != 0) return INVALID;
    if (!strcmp(card.mode, "notemp")) return UNKNOWN;
    *temp = card.temp;
    return OK;
}

API int nvmlDeviceGetPowerUsage(void *dev, unsigned *mw) {
    int r = enter(dev);
    if (!r) *mw = 50000;
    return r;
}

API int nvmlDeviceGetMaxClockInfo(void *dev, unsigned type, unsigned *mhz) {
    int r = enter(dev);
    if (r) return r;
    if (type != 0) return INVALID;
    *mhz = card.clock;
    return OK;
}

/* Drivers before R470 don't have the speed cap for all cards; those cards say so themselves. */
API int nvmlDeviceSetGpuLockedClocks(void *dev, unsigned min, unsigned max) {
    int shift, cap, r = enter(dev);
    if (r) return r;
    if (!card.caps) return UNSUPPORTED;
    if (!strcmp(card.mode, "noperm")) return NO_PERMISSION;
    if (min > max || max == 0) return INVALID;
    state(&shift, &cap);
    set_state(shift, max);
    log_line("cap", max);
    return OK;
}

API int nvmlDeviceResetGpuLockedClocks(void *dev) {
    int shift, cap, r = enter(dev);
    if (r) return r;
    if (!card.caps) return UNSUPPORTED;
    if (!strcmp(card.mode, "noperm")) return NO_PERMISSION;
    state(&shift, &cap);
    set_state(shift, 0);
    log_line("uncap", 0);
    return OK;
}

#ifndef OLD_DRIVER /* these two arrived with the R555 drivers */
static int check(ClockOffset *o) {
    if (o->version != ((unsigned)sizeof(ClockOffset) | 1u << 24)) { log_line("BAD_VERSION", o->version); return VERSION; }
    if (!card.offsets) return UNSUPPORTED;
    if (o->type != 0 || o->pstate != 0) { log_line("BAD_ARGUMENT", 0); return INVALID; }
    return OK;
}

API int nvmlDeviceGetClockOffsets(void *dev, ClockOffset *o) {
    static int unstable_reads;
    int shift, cap, r = enter(dev);
    if (r || (r = check(o))) return r;
    state(&shift, &cap);
    if (abs(shift) > card.margin && ++unstable_reads > 3) {
        log_line("DRIVER_RESTART", shift);
        set_state(shift = 0, 0); /* what Windows does after a graphics crash */
    }
    o->offset = strcmp(card.mode, "readszero") ? shift : 0;
    o->min = card.min;
    o->max = card.max;
    return OK;
}

API int nvmlDeviceSetClockOffsets(void *dev, ClockOffset *o) {
    static int zero_failures;
    int shift, cap, r = enter(dev);
    if (r || (r = check(o))) return r;
    if (!strcmp(card.mode, "noperm")) return NO_PERMISSION;
    if (o->offset < card.min || o->offset > card.max) { log_line("OUT_OF_RANGE", o->offset); return INVALID; }
    if (o->offset == 0 && zero_failures < card.badzero) { zero_failures++; return UNKNOWN; }
    state(&shift, &cap);
    set_state(o->offset, cap);
    log_line("shift", o->offset);
    return OK;
}
#endif

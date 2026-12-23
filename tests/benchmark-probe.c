/* Linux benchmark probe. Reuses the integration test's isolated libmpv IPC. */
#define mpv_command integration_command
#define mpv_initialize integration_initialize
#include "playback-history-probe.c"
#undef mpv_command
#undef mpv_initialize
#include <fcntl.h>
#include <stdint.h>
#include <time.h>
#include <unistd.h>

struct event {
    int id;
    int error;
    uint64_t reply_userdata;
    void *data;
};

static void record(const char *name, int64_t value) {
    static int fd = -2;
    if (fd == -2) {
        const char *var = getenv("COFFEE_BENCH_FD");
        fd = var ? atoi(var) : -1;
        if (fd >= 0)
            (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    }
    if (fd < 0)
        return;
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    char line[128];
    int size = snprintf(line, sizeof(line), "%lld %s %lld\n",
                        (long long)now.tv_sec * 1000000000 + now.tv_nsec,
                        name, (long long)value);
    if (size > 0 && size < sizeof(line)) {
        ssize_t written = write(fd, line, size);
        (void)written;
    }
}

int mpv_initialize(void *ctx) {
    if (getenv("COFFEE_BENCH_SDR")) {
        mpv_set_option_string(ctx, "target-trc", "srgb");
        mpv_set_option_string(ctx, "target-prim", "bt.709");
        mpv_set_option_string(ctx, "target-colorspace-hint", "no");
    }
    return integration_initialize(ctx);
}

int mpv_command(void *ctx, const char **args) {
    int rc = integration_command(ctx, args);
    if (rc >= 0) {
        if (!strcmp(args[0], "overlay-add") && !strcmp(args[1], "3"))
            record("thumbnail", 0);
        else if (!strcmp(args[0], "overlay-remove") && !strcmp(args[1], "3"))
            record("thumbnail-cleared", 0);
        else if (!strcmp(args[0], "set") && !strcmp(args[1], "lut") && args[2][0])
            record("lut-applied", 0);
    }
    return rc;
}

void *mpv_create(void) {
    void *(*create)(void) = dlsym(RTLD_NEXT, "mpv_create");
    record("core", 0);
    return create();
}

struct event *mpv_wait_event(void *ctx, double timeout) {
    static struct event *(*wait_event)(void *, double);
    if (!wait_event)
        wait_event = dlsym(RTLD_NEXT, "mpv_wait_event");
    struct event *event = wait_event(ctx, timeout);
    if (event->id == 21)  /* MPV_EVENT_PLAYBACK_RESTART */
        record("frame", 0);
    return event;
}

/* Aggregate synchronous property calls without logging each call. */
static int64_t calls, blocked;
int mpv_get_property(void *ctx, const char *name, int format, void *out) {
    static int (*get)(void *, const char *, int, void *);
    if (!get)
        get = dlsym(RTLD_NEXT, "mpv_get_property");
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    int rc = get(ctx, name, format, out);
    clock_gettime(CLOCK_MONOTONIC, &b);
    calls++;
    blocked += (b.tv_sec - a.tv_sec) * 1000000000LL + b.tv_nsec - a.tv_nsec;
    return rc;
}

void mpv_terminate_destroy(void *ctx) {
    void (*destroy)(void *) = dlsym(RTLD_NEXT, "mpv_terminate_destroy");
    record("gets", calls);
    record("get_ns", blocked);
    destroy(ctx);
}

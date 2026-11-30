/* Linux test probe: keep real libmpv rendering, expose test IPC and HUD text. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern int mpv_set_option_string(void *, const char *, const char *);

int mpv_initialize(void *ctx) {
    int (*initialize)(void *) = dlsym(RTLD_NEXT, "mpv_initialize");
    mpv_set_option_string(ctx, "gpu-sw", "yes");
    mpv_set_option_string(ctx, "input-ipc-server", getenv("COFFEE_TEST_IPC"));
    mpv_set_option_string(ctx, "ao", "null");
    return initialize(ctx);
}

int mpv_command(void *ctx, const char **args) {
    int (*command)(void *, const char **) = dlsym(RTLD_NEXT, "mpv_command");
    if (!strcmp(args[0], "osd-overlay") && !strcmp(args[1], "2") && args[3]) {
        const char *path = getenv("COFFEE_TEST_OSD");
        char staging[512];
        snprintf(staging, sizeof(staging), "%s.tmp", path);
        FILE *out = fopen(staging, "w");
        if (out) {
            fprintf(out, "%s %s\n%s", args[4], args[5], args[3]);
            fclose(out);
            rename(staging, path);
        }
    }
    return command(ctx, args);
}

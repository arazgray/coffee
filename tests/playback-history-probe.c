/* Linux test probe: keep real libmpv rendering, expose test IPC and HUD text. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern int mpv_set_option_string(void *, const char *, const char *);
extern char *mpv_get_property_string(void *, const char *);
extern void mpv_free(void *);

int mpv_initialize(void *ctx) {
    static atomic_int player_count;
    int (*initialize)(void *) = dlsym(RTLD_NEXT, "mpv_initialize");
    mpv_set_option_string(ctx, "gpu-sw", "yes");
    if (atomic_fetch_add(&player_count, 1) == 0)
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
    int result = command(ctx, args);
    const char *editor = getenv("COFFEE_TEST_PHOTO_EDITOR");
    if (result >= 0 && editor && !strcmp(args[0], "overlay-add") && !strcmp(args[1], "4")) {
        char staging[512];
        snprintf(staging, sizeof(staging), "%s.tmp", editor);
        FILE *out = fopen(staging, "w");
        if (out) {
            fprintf(out, "%s %s %s %s\n", args[2], args[3], args[10], args[11]);
            if (args[4][0] == '&') {
                const unsigned char *pixels = (void *)strtoull(args[4] + 1, NULL, 10);
                size_t w = strtoul(args[7], NULL, 10), h = strtoul(args[8], NULL, 10);
                size_t stride = strtoul(args[9], NULL, 10);
                const unsigned char *center = pixels + (h / 2) * stride + (w / 2) * 4;
                fprintf(out, "%u %u %u\n", center[2], center[1], center[0]);
            }
            fclose(out);
            rename(staging, editor);
        }
    }
    const char *trace = getenv("COFFEE_TEST_PHOTO_TRANSITIONS");
    if (result >= 0 && trace && args[1] && !strcmp(args[1], "1")) {
        if (!strcmp(args[0], "overlay-add") && args[4][0] == '&') {
            const unsigned char *pixels = (void *)strtoull(args[4] + 1, NULL, 10);
            size_t w = strtoul(args[7], NULL, 10), h = strtoul(args[8], NULL, 10);
            size_t stride = strtoul(args[9], NULL, 10);
            const unsigned char *left = pixels + (h / 2) * stride + (w / 4) * 4;
            const unsigned char *right = pixels + (h / 2) * stride + (3 * w / 4) * 4;
            FILE *out = fopen(trace, "a");
            if (out) {
                fprintf(out, "%u %u %u %u %u %u\n",
                        left[2], left[0], left[3], right[2], right[0], right[3]);
                fclose(out);
            }
        } else if (!strcmp(args[0], "overlay-remove")) {
            FILE *out = fopen(trace, "a");
            if (out) {
                fputs("done\n", out);
                fclose(out);
            }
        }
    }
    const char *gallery = getenv("COFFEE_TEST_GALLERY");
    if (result >= 0 && gallery && !strcmp(args[0], "set") &&
        !strcmp(args[1], "stream-open-filename") &&
        !strncmp(args[2], "coffee-ram://", strlen("coffee-ram://"))) {
        char *path = mpv_get_property_string(ctx, "path");
        FILE *out = fopen(gallery, "a");
        if (out) {
            if (path)
                fprintf(out, "cached %s\n", path);
            fclose(out);
        }
        if (path)
            mpv_free(path);
    }
    if (result >= 0 && gallery && args[1] &&
        (!strcmp(args[1], "6") || !strcmp(args[1], "7") || !strcmp(args[1], "8"))) {
        FILE *out = fopen(gallery, "a");
        if (out) {
            if (!strcmp(args[0], "overlay-add") && args[4][0] == '&') {
                const unsigned char *pixels = (void *)strtoull(args[4] + 1, NULL, 10);
                size_t w = strtoul(args[7], NULL, 10), h = strtoul(args[8], NULL, 10);
                size_t stride = strtoul(args[9], NULL, 10), painted = 0;
                if (!strcmp(args[1], "6")) {
                    for (size_t y = 0; y < h; ++y)
                        for (size_t x = 0; x < w; ++x)
                            painted += pixels[y * stride + x * 4 + 3] != 0;
                    fprintf(out, "%s add %zu\n", args[1], painted);
                } else {
                    fprintf(out, "%s add\n", args[1]);
                }
            } else if (!strcmp(args[0], "overlay-remove")) {
                fprintf(out, "%s remove\n", args[1]);
            }
            fclose(out);
        }
    }
    return result;
}

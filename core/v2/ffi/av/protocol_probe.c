/*
 * D82 regression probe: the pinned libav must expose the `file` protocol.
 *
 * The shipped offline asset is opened by local path, so avformat_open_input
 * needs the URLProtocol registered by libavformat/file.c.  A missing protocol
 * is a hard failure here (never a skip): this test enumerates the linked
 * input protocols and then actually opens a temporary local file through the
 * same libav URL layer the production demuxer uses.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <libavformat/avformat.h>
#include <libavformat/avio.h>

static int file_protocol_registered(void)
{
    void *opaque = NULL;
    const char *name;

    while ((name = avio_enum_protocols(&opaque, 0)) != NULL) {
        if (strcmp(name, "file") == 0)
            return 1;
    }
    return 0;
}

static int local_file_opens(void)
{
    char path[] = "/tmp/strimserver-protocol-probe-XXXXXX";
    int fd = mkstemp(path);
    if (fd < 0) {
        perror("mkstemp");
        return 0;
    }
    if (write(fd, "probe", 5) != 5) {
        perror("write");
        close(fd);
        unlink(path);
        return 0;
    }
    close(fd);

    AVIOContext *ctx = NULL;
    int rc = avio_open(&ctx, path, AVIO_FLAG_READ);
    int opened = rc >= 0;

    if (opened)
        avio_close(ctx);
    else
        fprintf(stderr, "avio_open(%s) failed: %d\n", path, rc);

    unlink(path);
    return opened;
}

int main(void)
{
    if (!file_protocol_registered()) {
        fprintf(stderr, "D82: libav input protocols do not include 'file'\n");
        return 1;
    }
    if (!local_file_opens()) {
        fprintf(stderr, "D82: libav cannot open a local path through 'file'\n");
        return 1;
    }
    printf("D82: libav 'file' protocol is registered and opens local paths\n");
    return 0;
}

/* usbreset — ioctl USBDEVFS_RESET helper for the CH341 bridge.
 *
 *   cc -O2 -o usbreset usbreset.c && ./usbreset /dev/bus/usb/003/008
 *
 * Use when the CH341 wedges (MISO echo storm / no IN bytes). Rebinding
 * the kernel driver is NOT needed: the daemon claims interface 0 per run.
 */
#include <errno.h>
#include <linux/usbdevice_fs.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <fcntl.h>

int main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "usage: %s /dev/bus/usb/BBB/DDD\n", argv[0]);
        return 2;
    }
    int fd = open(argv[1], O_WRONLY);
    if (fd < 0) {
        fprintf(stderr, "open %s: %s\n", argv[1], strerror(errno));
        return 1;
    }
    if (ioctl(fd, USBDEVFS_RESET, 0) < 0) {
        fprintf(stderr, "USBDEVFS_RESET: %s\n", strerror(errno));
        close(fd);
        return 1;
    }
    close(fd);
    printf("reset %s ok\n", argv[1]);
    return 0;
}

#include <assert.h>
#include <arpa/inet.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#include <rfb/rfbclient.h>

int main(void) {
    int peer[2];
    assert(!socketpair(AF_UNIX, SOCK_STREAM, 0, peer));
    struct timeval deadline = {.tv_sec = 2};
    assert(!setsockopt(peer[1], SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof(deadline)));
    rfbClient *client = rfbGetClient(8, 3, 4);
    assert(client);
    client->sock = peer[0];
    client->screen.id = htonl(1);
    client->screen.width = htons(440);
    client->screen.height = htons(832);
    assert(SendExtDesktopSize(client, 800, 600));

    /* SetDesktopSize header + one existing display entry. */
    const uint8_t expected[] = {
        rfbSetDesktopSize, 0, 0x03, 0x20, 0x02, 0x58, 1, 0,
        0, 0, 0, 1, 0, 0, 0, 0, 0x03, 0x20, 0x02, 0x58, 0, 0, 0, 0
    };
    uint8_t packet[sizeof(expected)];
    assert(recv(peer[1], packet, sizeof(packet), MSG_WAITALL) == sizeof(packet));
    assert(memcmp(packet, expected, sizeof(packet)) == 0);
    assert(ntohl(client->screen.id) == 1);
    rfbClientCleanup(client);
    close(peer[1]);
    return 0;
}

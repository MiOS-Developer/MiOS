/* Developer-only synthetic transport FD fixture. No Wayland or app payload. */
#define _GNU_SOURCE
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>
#include <string.h>
#include <stdio.h>
#include <fcntl.h>
#include <errno.h>

int main(void) {
    int type=0, fd=-1;
    socklen_t len=sizeof(type);
    if (getsockopt(3,SOL_SOCKET,SO_TYPE,&type,&len)<0 || type!=SOCK_SEQPACKET)
        return 10;
    if (send(3,"OPEN",4,MSG_NOSIGNAL)!=4) return 11;
    char reply[2]={0};
    struct iovec iov={.iov_base=reply,.iov_len=sizeof(reply)};
    union { struct cmsghdr align; char bytes[CMSG_SPACE(sizeof(int))]; } control;
    memset(&control,0,sizeof(control));
    struct msghdr message={.msg_iov=&iov,.msg_iovlen=1,
        .msg_control=control.bytes,.msg_controllen=sizeof(control.bytes)};
    ssize_t got=recvmsg(3,&message,MSG_CMSG_CLOEXEC);
    if (got!=2 || memcmp(reply,"OK",2) || message.msg_flags&(MSG_TRUNC|MSG_CTRUNC)) return 12;
    struct cmsghdr *h=CMSG_FIRSTHDR(&message);
    if (!h || h->cmsg_level!=SOL_SOCKET || h->cmsg_type!=SCM_RIGHTS ||
        h->cmsg_len!=CMSG_LEN(sizeof(fd)) || message.msg_controllen>CMSG_SPACE(sizeof(fd))) return 13;
    memcpy(&fd,CMSG_DATA(h),sizeof(fd));
    if (fd<0 || !(fcntl(fd,F_GETFD)&FD_CLOEXEC)) return 14;
    type=0;len=sizeof(type);
    if (getsockopt(fd,SOL_SOCKET,SO_TYPE,&type,&len)<0 || type!=SOCK_STREAM) return 15;
    if (send(fd,"ping",4,MSG_NOSIGNAL)!=4) return 16;
    char data[4]={0};size_t n=0;
    while (n<sizeof(data)) {
        got=recv(fd,data+n,sizeof(data)-n,0);
        if (got<=0) return 17;
        n+=(size_t)got;
    }
    if (memcmp(data,"pong",4)) return 18;
    close(fd);close(3);
    puts("private synthetic SCM_RIGHTS transport passed");
    return 0;
}

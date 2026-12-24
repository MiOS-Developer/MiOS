// SPDX-License-Identifier: MIT
/* AI-hint: PAM module of ADR-0033 D3: after the password, it asks the local Portal (over its root-only unix socket) to
 * open an approval request, shows the owner the two-digit number through the PAM conversation, waits up to timeout= seconds
 * and succeeds only for a confirmed Allow from the owner's other MiOS screen. No answer, a refusal, a socket that is not
 * root's, or anything unexpected is a no. In dry_run it asks the same, logs "this sign-in would have been refused" and
 * lets in. As a session module with `notify` it tells the Portal about the connection (never refuses anything).
 * Services that run as the person, not as root (person=hyprlock:wayvnc), cannot reach the root-only socket nor PAM's
 * root-only code file: they ask the small root helper on person_socket= (mios-sign-in-helper), which answers only for the
 * caller's own account, only with that account's right password, and relays approvals to the Portal. With `code` the
 * module asks for the code of the person's app there (anything but six digits: the approval comes next, since hyprlock
 * never sends an empty answer); `code forward_pass` reads one
 * field, "password followed by the six digits", as pam_google_authenticator's forward_pass does. For any other service
 * `code` does nothing (pam_google_authenticator, which runs as root, checks the code there).
 * AI-related: usr/lib/mios/mios_sign_in.py, usr/lib/pam.d/mios-second-factor, usr/lib/mios/agent-pipe/mios_pipe/approvals.py,
 *   usr/lib/systemd/system/mios-sign-in.socket, usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md
 * Build: cc -O2 -fPIC -shared -Wall -Wextra -o pam_mios_approve.so pam_mios_approve.c -lpam
 * Arguments: socket=<path> timeout=<s> numbers=0|1 dry_run ask=0 notify person=<svc:svc> person_socket=<path> code
 *   forward_pass
 */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <syslog.h>
#include <time.h>
#include <unistd.h>

#include <security/pam_appl.h>
#include <security/pam_ext.h>
#include <security/pam_modules.h>

#define DEFAULT_SOCKET "/run/mios-sign-in/sign-in.sock"
#define MAX_ANSWER 4096
#define MAX_FIELD 256
#define MAX_PASS 512

struct opts {
	const char *socket;
	int timeout;
	int numbers;
	int dry_run;
	int ask;
	int notify;
	const char *person;
	const char *person_socket;
	int code;
	int forward_pass;
};

static void parse(int argc, const char **argv, struct opts *o)
{
	o->socket = DEFAULT_SOCKET;
	o->timeout = 60;
	o->numbers = 1;
	o->dry_run = 0;
	o->ask = 1;
	o->notify = 0;
	o->person = "";
	o->person_socket = NULL;
	o->code = 0;
	o->forward_pass = 0;
	for (int i = 0; i < argc; i++) {
		const char *a = argv[i];
		if (!strncmp(a, "socket=", 7) && a[7] == '/')
			o->socket = a + 7;
		else if (!strncmp(a, "timeout=", 8))
			o->timeout = atoi(a + 8);
		else if (!strcmp(a, "numbers=0"))
			o->numbers = 0;
		else if (!strcmp(a, "numbers=1"))
			o->numbers = 1;
		else if (!strcmp(a, "dry_run"))
			o->dry_run = 1;
		else if (!strcmp(a, "ask=0"))
			o->ask = 0;
		else if (!strcmp(a, "notify"))
			o->notify = 1;
		else if (!strncmp(a, "person=", 7))
			o->person = a + 7;
		else if (!strncmp(a, "person_socket=", 14) && a[14] == '/')
			o->person_socket = a + 14;
		else if (!strcmp(a, "code"))
			o->code = 1;
		else if (!strcmp(a, "forward_pass"))
			o->forward_pass = 1;
	}
	if (o->timeout < 5)
		o->timeout = 5;
	if (o->timeout > 600)
		o->timeout = 600;
}

/* Whether `name` is one of the colon-separated `list`. */
static int listed(const char *list, const char *name)
{
	size_t n = strlen(name);
	for (const char *p = list; n && p && *p;) {
		const char *end = strchr(p, ':');
		size_t len = end ? (size_t)(end - p) : strlen(p);
		if (len == n && !strncmp(p, name, n))
			return 1;
		p = end ? end + 1 : NULL;
	}
	return 0;
}

/* Only root (or, for a caller that is not root, this caller itself) can have made the socket and its folder; anyone else
 * could stand in for the Portal and say yes. The helper's socket is open to everybody (open_mode): what counts is that
 * nobody else could have put it there. */
static int trusted(const char *path, int open_mode)
{
	struct stat st;
	char dir[sizeof(((struct sockaddr_un *)0)->sun_path)];
	uid_t me = geteuid();
	if (strlen(path) >= sizeof(dir))
		return 0;
	if (lstat(path, &st) || !S_ISSOCK(st.st_mode) || (st.st_uid != 0 && st.st_uid != me) || (!open_mode && (st.st_mode & 077)))
		return 0;
	strcpy(dir, path);
	char *slash = strrchr(dir, '/');
	if (!slash || slash == dir)
		return 0;
	*slash = '\0';
	if (lstat(dir, &st) || !S_ISDIR(st.st_mode) || (st.st_uid != 0 && st.st_uid != me) || (st.st_mode & 022))
		return 0;
	return 1;
}

/* application/x-www-form-urlencoded value */
static void put(char *out, size_t size, const char *name, const char *value)
{
	size_t n = strlen(out);
	static const char hex[] = "0123456789ABCDEF";
	n += (size_t)snprintf(out + n, n < size ? size - n : 0, "%s%s=", n ? "&" : "", name);
	for (const unsigned char *p = (const unsigned char *)(value ? value : ""); *p && n + 4 < size; p++) {
		if ((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') || (*p >= '0' && *p <= '9') || strchr("-._~", *p)) {
			out[n++] = (char)*p;
		} else {
			out[n++] = '%';
			out[n++] = hex[*p >> 4];
			out[n++] = hex[*p & 15];
		}
	}
	out[n < size ? n : size - 1] = '\0';
}

/* One HTTP/1.1 request over the unix socket. Returns the status (200 ...) and the body in `body`, or -1. */
static int call(const char *sock, int open_mode, const char *path, const char *form, int wait_s, char *body, size_t size)
{
	int fd = -1, status = -1;
	char req[4096], answer[MAX_ANSWER + 1];
	size_t got = 0;
	struct sockaddr_un sa = { .sun_family = AF_UNIX };
	body[0] = '\0';
	if (!sock || strlen(sock) >= sizeof(sa.sun_path) || !trusted(sock, open_mode))
		return -1;
	strcpy(sa.sun_path, sock);
	fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -1;
	if (connect(fd, (struct sockaddr *)&sa, sizeof(sa)))
		goto out;
	int len = snprintf(req, sizeof(req),
			   "POST %s HTTP/1.1\r\nHost: localhost\r\nAccept: text/plain\r\nConnection: close\r\n"
			   "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: %zu\r\n\r\n%s",
			   path, strlen(form), form);
	if (len <= 0 || (size_t)len >= sizeof(req) || write(fd, req, (size_t)len) != len)
		goto out;
	struct timespec start;
	clock_gettime(CLOCK_BOOTTIME, &start);
	for (;;) {
		struct timespec now;
		clock_gettime(CLOCK_BOOTTIME, &now);
		long left = (long)wait_s * 1000 - ((now.tv_sec - start.tv_sec) * 1000 + (now.tv_nsec - start.tv_nsec) / 1000000);
		if (left <= 0)
			goto out;
		struct pollfd p = { .fd = fd, .events = POLLIN };
		int r = poll(&p, 1, (int)left);
		if (r < 0 && errno == EINTR)
			continue;
		if (r <= 0)
			goto out;
		ssize_t n = read(fd, answer + got, MAX_ANSWER - got);
		if (n < 0 && errno == EINTR)
			continue;
		if (n <= 0)
			break;
		got += (size_t)n;
		if (got >= MAX_ANSWER)
			goto out;
	}
	answer[got] = '\0';
	if (sscanf(answer, "HTTP/1.%*d %d", &status) != 1)
		goto out;
	char *text = strstr(answer, "\r\n\r\n");
	if (!text) {
		status = -1;
		goto out;
	}
	text += 4;
	/* chunked answers are not expected: the Portal sends a Content-Length; take the first line */
	size_t n = strcspn(text, "\r\n");
	if (n >= size)
		n = size - 1;
	memcpy(body, text, n);
	body[n] = '\0';
out:
	explicit_bzero(req, sizeof(req));
	close(fd);
	return status;
}

static const char *item(pam_handle_t *pamh, int type)
{
	const void *v = NULL;
	if (pam_get_item(pamh, type, &v) != PAM_SUCCESS || !v)
		return "";
	return (const char *)v;
}

static int verdict(pam_handle_t *pamh, const struct opts *o, int ok, const char *user, const char *why)
{
	const char *service = item(pamh, PAM_SERVICE);
	if (ok) {
		pam_syslog(pamh, LOG_INFO, "mios second factor: %s approved for %s", service, user);
		return PAM_SUCCESS;
	}
	if (o->dry_run) {
		pam_syslog(pamh, LOG_NOTICE, "mios second factor (dry run): this sign-in would have been refused (%s, %s: %s)",
			   service, user, why);
		pam_info(pamh, "MiOS dry run: this sign-in would have been refused (%s). It goes on.", why);
		return PAM_SUCCESS;
	}
	pam_syslog(pamh, LOG_NOTICE, "mios second factor: %s refused for %s (%s)", service, user, why);
	pam_info(pamh, "This sign-in was not allowed: %s. Your key or the code of your app still work.", why);
	return PAM_AUTH_ERR;
}

/* A service of the person's own (hyprlock, wayvnc): it asks the root helper, not the Portal's root-only socket. */
static int as_person(pam_handle_t *pamh, const struct opts *o)
{
	return o->person_socket && listed(o->person, item(pamh, PAM_SERVICE));
}

/* `code`: the code of the person's app, checked by the root helper together with the password (so the helper never
 * answers anyone who does not know it). PAM_IGNORE when this service is not the person's or nothing was typed. */
static int code_mode(pam_handle_t *pamh, const struct opts *o, const char *user)
{
	char form[4096] = "", body[64], pass[MAX_PASS], code[16];
	char *typed = NULL;
	int rc = PAM_AUTH_ERR;
	if (!as_person(pamh, o))
		return PAM_IGNORE;
	if (o->forward_pass) {
		const char *field = NULL;
		if (pam_get_authtok(pamh, PAM_AUTHTOK, &field, NULL) != PAM_SUCCESS || !field)
			return PAM_AUTH_ERR;
		size_t n = strlen(field);
		if (n <= 6 || n - 6 >= sizeof(pass) || strspn(field + n - 6, "0123456789") != 6)
			return PAM_IGNORE;      /* no code at the end: the whole field is the password */
		memcpy(pass, field, n - 6);
		pass[n - 6] = '\0';
		memcpy(code, field + n - 6, 7);
	} else {
		const char *tok = item(pamh, PAM_AUTHTOK);
		if (!*tok || strlen(tok) >= sizeof(pass))
			return PAM_IGNORE;
		strcpy(pass, tok);
		/* hyprlock sends no empty answer (ignore_empty_input), so anything that is not a code asks the other screens. */
		if (pam_prompt(pamh, PAM_PROMPT_ECHO_ON, &typed,
			       "Code of your app (no code: type x to ask another MiOS screen): ") != PAM_SUCCESS || !typed) {
			rc = PAM_IGNORE;
			goto out;
		}
		size_t n = 0;
		for (const char *p = typed; *p && n < sizeof(code); p++)
			if (*p != ' ' && *p != '\t')
				code[n++] = *p;
		if (n != 6 || strspn(typed, "0123456789 \t") != strlen(typed)) {
			rc = PAM_IGNORE;      /* not a code: nothing is asked of the helper, no attempt is spent */
			goto out;
		}
		code[n] = '\0';
	}
	put(form, sizeof(form), "user", user);
	put(form, sizeof(form), "service", item(pamh, PAM_SERVICE));
	put(form, sizeof(form), "password", pass);
	put(form, sizeof(form), "code", code);
	if (call(o->person_socket, 1, "/code", form, 10, body, sizeof(body)) == 200 && !strcmp(body, "ok")) {
		if (o->forward_pass && pam_set_item(pamh, PAM_AUTHTOK, pass) != PAM_SUCCESS)
			goto out;
		pam_syslog(pamh, LOG_INFO, "mios second factor: %s took the code of %s", item(pamh, PAM_SERVICE), user);
		rc = PAM_SUCCESS;
	}
out:
	explicit_bzero(form, sizeof(form));
	explicit_bzero(pass, sizeof(pass));
	explicit_bzero(code, sizeof(code));
	if (typed) {
		explicit_bzero(typed, strlen(typed));
		free(typed);
	}
	return rc;
}

PAM_EXTERN int pam_sm_authenticate(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)flags;
	struct opts o;
	const char *user = NULL;
	char form[4096] = "", body[MAX_FIELD + 64], id[MAX_FIELD], number[8];
	parse(argc, argv, &o);
	if (pam_get_user(pamh, &user, NULL) != PAM_SUCCESS || !user || !*user)
		return PAM_USER_UNKNOWN;
	if (o.code)
		return code_mode(pamh, &o, user);
	if (!o.ask)
		return verdict(pamh, &o, 0, user, "no second factor was given");
	const int person = as_person(pamh, &o);
	const char *sock = person ? o.person_socket : o.socket;
	if (person) {       /* the helper answers only someone who knows the password, which pam_unix checked just now */
		const char *tok = item(pamh, PAM_AUTHTOK);
		if (!*tok)
			return verdict(pamh, &o, 0, user, "no password to ask with");
		put(form, sizeof(form), "password", tok);
	}
	put(form, sizeof(form), "user", user);
	put(form, sizeof(form), "service", item(pamh, PAM_SERVICE));
	put(form, sizeof(form), "rhost", item(pamh, PAM_RHOST));
	put(form, sizeof(form), "tty", item(pamh, PAM_TTY));
	put(form, sizeof(form), "numbers", o.numbers ? "1" : "0");
	int status = call(sock, person, "/portal/approvals/open", form, 10, body, sizeof(body));
	explicit_bzero(form, sizeof(form));
	if (status != 200)
		return verdict(pamh, &o, 0, user, status < 0 ? "the Portal does not answer" : "the Portal could not open a request");
	if (sscanf(body, "ok %255s %7s", id, number) != 2) {
		/* "refused <why>": too many requests from this source, nobody to ask, the database does not answer */
		return verdict(pamh, &o, 0, user, strncmp(body, "refused ", 8) ? "an answer MiOS does not know" : body + 8);
	}
	if (o.numbers)
		pam_info(pamh, "Someone typed your password correctly. To let this sign-in in, choose %s on another MiOS screen of yours.", number);
	else
		pam_info(pamh, "Someone typed your password correctly. Allow this sign-in on another MiOS screen of yours.");
	form[0] = '\0';
	put(form, sizeof(form), "id", id);
	status = call(sock, person, "/portal/approvals/wait", form, o.timeout + 5, body, sizeof(body));
	if (status == 200 && !strcmp(body, "allow"))
		return verdict(pamh, &o, 1, user, "");
	return verdict(pamh, &o, 0, user,
		       status != 200 ? "the Portal does not answer" :
		       !strcmp(body, "deny") ? "the owner said no" :
		       !strcmp(body, "timeout") ? "nobody answered in time" : "the database does not answer");
}

PAM_EXTERN int pam_sm_setcred(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)pamh; (void)flags; (void)argc; (void)argv;
	return PAM_IGNORE;
}

/* `session optional pam_mios_approve.so notify`: the owner's other screens hear of the connection. It never refuses. */
PAM_EXTERN int pam_sm_open_session(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)flags;
	struct opts o;
	const char *user = NULL;
	char form[2048] = "", body[64];
	parse(argc, argv, &o);
	if (!o.notify || pam_get_user(pamh, &user, NULL) != PAM_SUCCESS || !user)
		return PAM_IGNORE;
	put(form, sizeof(form), "user", user);
	put(form, sizeof(form), "service", item(pamh, PAM_SERVICE));
	put(form, sizeof(form), "rhost", item(pamh, PAM_RHOST));
	put(form, sizeof(form), "tty", item(pamh, PAM_TTY));
	if (!as_person(pamh, &o))         /* a person's own service has no session phase that needs it */
		call(o.socket, 0, "/portal/approvals/connected", form, 3, body, sizeof(body));
	return PAM_IGNORE;
}

PAM_EXTERN int pam_sm_close_session(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)pamh; (void)flags; (void)argc; (void)argv;
	return PAM_IGNORE;
}

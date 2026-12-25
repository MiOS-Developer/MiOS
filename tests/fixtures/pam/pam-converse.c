// SPDX-License-Identifier: MIT
/* AI-hint: Test harness: one PAM sign-in against a throwaway PAM folder (pam_start_confdir), unprivileged. It answers the
 * prompts from its arguments in order and prints every prompt and message, then the result. Never a live /etc/pam.d.
 * AI-related: src/mios-rs/mios-tests/src/security_accounts/sign_in.rs, tests/fixtures/pam/pam_mios_test_unix.c
 * usage: pam-converse <confdir> <service> <user> [--rhost H] [--] answer...
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <security/pam_appl.h>

static char **answers;
static int n_answers, next;

static int conv(int n, const struct pam_message **msg, struct pam_response **resp, void *data)
{
	(void)data;
	struct pam_response *r = calloc((size_t)n, sizeof(*r));
	if (!r)
		return PAM_BUF_ERR;
	for (int i = 0; i < n; i++) {
		switch (msg[i]->msg_style) {
		case PAM_PROMPT_ECHO_OFF:
		case PAM_PROMPT_ECHO_ON:
			printf("PROMPT: %s\n", msg[i]->msg);
			if (next >= n_answers) {
				printf("NO-ANSWER\n");
				free(r);
				return PAM_CONV_ERR;
			}
			r[i].resp = strdup(answers[next++]);
			break;
		case PAM_TEXT_INFO:
			printf("INFO: %s\n", msg[i]->msg);
			break;
		case PAM_ERROR_MSG:
			printf("ERROR: %s\n", msg[i]->msg);
			break;
		}
	}
	fflush(stdout);
	*resp = r;
	return PAM_SUCCESS;
}

int main(int argc, char **argv)
{
	if (argc < 4) {
		fprintf(stderr, "usage: pam-converse <confdir> <service> <user> [--rhost H] [--] answer...\n");
		return 2;
	}
	const char *rhost = NULL;
	int i = 4;
	if (i + 1 < argc && !strcmp(argv[i], "--rhost")) {
		rhost = argv[i + 1];
		i += 2;
	}
	if (i < argc && !strcmp(argv[i], "--"))
		i++;
	answers = argv + i;
	n_answers = argc - i;
	struct pam_conv c = { conv, NULL };
	pam_handle_t *pamh = NULL;
	int rc = pam_start_confdir(argv[2], argv[3], &c, argv[1], &pamh);
	if (rc != PAM_SUCCESS) {
		printf("RESULT: start %s\n", pam_strerror(pamh, rc));
		return 1;
	}
	if (rhost)
		pam_set_item(pamh, PAM_RHOST, rhost);
	rc = pam_authenticate(pamh, 0);
	printf("RESULT: %s\n", rc == PAM_SUCCESS ? "success" : pam_strerror(pamh, rc));
	pam_end(pamh, rc);
	return rc == PAM_SUCCESS ? 0 : 1;
}

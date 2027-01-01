// SPDX-License-Identifier: MIT
/* AI-hint: Test stand-in for pam_unix against a fake user database (db=<file> of "user:password" lines), so PAM
 * conversation tests run unprivileged and never read /etc/shadow. It keeps pam_unix's try_first_pass / use_first_pass rules.
 * AI-related: src/mios-rs/mios-tests/src/security_accounts/sign_in.rs, tests/fixtures/pam/pam-converse.c
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <security/pam_appl.h>
#include <security/pam_ext.h>
#include <security/pam_modules.h>

PAM_EXTERN int pam_sm_authenticate(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)flags;
	const char *db = NULL, *user = NULL, *pass = NULL;
	int use_first = 0, try_first = 0;
	for (int i = 0; i < argc; i++) {
		if (!strncmp(argv[i], "db=", 3))
			db = argv[i] + 3;
		else if (!strcmp(argv[i], "use_first_pass"))
			use_first = 1;
		else if (!strcmp(argv[i], "try_first_pass"))
			try_first = 1;
	}
	if (!db || pam_get_user(pamh, &user, NULL) != PAM_SUCCESS)
		return PAM_AUTH_ERR;
	const void *tok = NULL;
	pam_get_item(pamh, PAM_AUTHTOK, &tok);
	if (use_first) {
		if (!tok)
			return PAM_AUTHTOK_RECOVERY_ERR;
		pass = tok;
	} else if (try_first && tok) {
		pass = tok;
	} else {
		if (pam_get_authtok(pamh, PAM_AUTHTOK, &pass, NULL) != PAM_SUCCESS || !pass)
			return PAM_AUTH_ERR;
	}
	FILE *f = fopen(db, "r");
	if (!f)
		return PAM_AUTHINFO_UNAVAIL;
	char line[512];
	int ok = 0;
	size_t ul = strlen(user);
	while (fgets(line, sizeof(line), f)) {
		line[strcspn(line, "\n")] = '\0';
		if (!strncmp(line, user, ul) && line[ul] == ':' && !strcmp(line + ul + 1, pass) && *pass)
			ok = 1;
	}
	fclose(f);
	return ok ? PAM_SUCCESS : PAM_AUTH_ERR;
}

PAM_EXTERN int pam_sm_setcred(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)pamh; (void)flags; (void)argc; (void)argv;
	return PAM_SUCCESS;
}

// SPDX-License-Identifier: MIT
/* AI-hint: Test stand-in for a FIDO2 key that is plugged in and touched: succeeds while the file touched=<path> exists,
 * fails without a word otherwise (as pam_u2f does with no key). It honours nouserok/alwaysok only to prove the stacks never
 * pass them. AI-related: src/mios-rs/mios-tests/src/security_accounts/sign_in.rs
 */
#include <string.h>
#include <unistd.h>
#include <security/pam_appl.h>
#include <security/pam_ext.h>
#include <security/pam_modules.h>

PAM_EXTERN int pam_sm_authenticate(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)flags;
	const char *touched = NULL;
	for (int i = 0; i < argc; i++) {
		if (!strncmp(argv[i], "touched=", 8))
			touched = argv[i] + 8;
		else if (!strcmp(argv[i], "alwaysok") || !strcmp(argv[i], "nouserok"))
			return PAM_SUCCESS;
	}
	if (touched && access(touched, F_OK) == 0) {
		pam_info(pamh, "Please touch the device.");
		return PAM_SUCCESS;
	}
	return PAM_AUTH_ERR;
}

PAM_EXTERN int pam_sm_setcred(pam_handle_t *pamh, int flags, int argc, const char **argv)
{
	(void)pamh; (void)flags; (void)argc; (void)argv;
	return PAM_SUCCESS;
}

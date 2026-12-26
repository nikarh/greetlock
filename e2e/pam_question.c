// A PAM module that says something and asks for a code after the password, as one for one-time codes does

#include <security/pam_appl.h>
#include <security/pam_modules.h>
#include <stdlib.h>
#include <string.h>

int pam_sm_authenticate(pam_handle_t *handle, int flags, int argc, const char **argv) {
    const struct pam_conv *conv = NULL;
    if (pam_get_item(handle, PAM_CONV, (const void **)&conv) != PAM_SUCCESS || !conv)
        return PAM_AUTH_ERR;
    const struct pam_message info = {PAM_TEXT_INFO, "A code was sent to your phone"};
    const struct pam_message question = {PAM_PROMPT_ECHO_ON, "Code: "};
    const struct pam_message *messages[] = {&info, &question};
    struct pam_response *answers = NULL;
    if (conv->conv(2, messages, &answers, conv->appdata_ptr) != PAM_SUCCESS || !answers)
        return PAM_AUTH_ERR;
    int right = answers[1].resp && strcmp(answers[1].resp, "123456") == 0;
    free(answers[1].resp);
    free(answers);
    return right ? PAM_SUCCESS : PAM_AUTH_ERR;
}

int pam_sm_setcred(pam_handle_t *handle, int flags, int argc, const char **argv) {
    return PAM_SUCCESS;
}

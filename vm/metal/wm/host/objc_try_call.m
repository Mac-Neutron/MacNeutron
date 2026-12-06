#import <Foundation/Foundation.h>
#include <stdio.h>

typedef unsigned int (*mn_wm_unix_fn_t)(void *params);

unsigned int mn_objc_try_call(mn_wm_unix_fn_t fn, void *params, unsigned int slot, unsigned int err_status, int log_err) {
    @try {
        return fn(params);
    } @catch (id e) {
        if (log_err) {
            fprintf(stderr, "mn-winemetal: slot %u raised %s\n", slot, [[e description] UTF8String]);
        }
        return err_status;
    }
}

// @author kongweiguang
// 用户态临时路径重定向：Weston 编译期把后端/壳模块路径写死为 /usr/lib/x86_64-linux-gnu/...，
// 本 shim 仅拦截 dlopen，将这两个模块目录映射到 /var/tmp 用户态解包的目录；
// 不修改系统目录、不拦截网络/输入/剪贴板，仅用于隔离 headless Wayland 验收。
#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef void *(*dlopen_fn)(const char *, int);

/// 将编译期模块前缀映射到环境变量给出的临时目录；异常/超长路径回退原值。
const char *p23_map_path(const char *path, char *buffer, size_t size) {
    if (path == NULL) {
        return path;
    }
    const char *modules = getenv("P23_WESTON_MODULES");
    const char *shell = getenv("P23_WESTON_SHELL");
    const char *libdir = getenv("P23_WESTON_LIBDIR");
    const char *module_prefix = "/usr/lib/x86_64-linux-gnu/libweston-9/";
    const char *shell_prefix = "/usr/lib/x86_64-linux-gnu/weston/";
    const char *helper_prefix = "/usr/lib/x86_64-linux-gnu/weston-";
    if (modules != NULL && strncmp(path, module_prefix, strlen(module_prefix)) == 0) {
        if (snprintf(buffer, size, "%s/%s", modules, path + strlen(module_prefix)) < (int)size) {
            return buffer;
        }
    }
    if (shell != NULL && strncmp(path, shell_prefix, strlen(shell_prefix)) == 0) {
        if (snprintf(buffer, size, "%s/%s", shell, path + strlen(shell_prefix)) < (int)size) {
            return buffer;
        }
    }
    if (libdir != NULL && strncmp(path, helper_prefix, strlen(helper_prefix)) == 0) {
        if (snprintf(buffer, size, "%s/%s", libdir, path + strlen("/usr/lib/x86_64-linux-gnu/")) < (int)size) {
            return buffer;
        }
    }
    return path;
}

/// 拦截 dlopen 并先解析真实符号；仅重映射固定安装前缀，其余库加载保持不变。
void *dlopen(const char *filename, int flags) {
    static dlopen_fn real_dlopen = NULL;
    if (real_dlopen == NULL) {
        real_dlopen = (dlopen_fn)dlsym(RTLD_NEXT, "dlopen");
    }
    char mapped[PATH_MAX];
    const char *target = p23_map_path(filename, mapped, sizeof mapped);
    return real_dlopen(target, flags);
}

/// 拦截 execve 并把 Weston 辅助程序固定安装路径映射到用户态解包目录；不改变其他进程。
int execve(const char *pathname, char *const argv[], char *const envp[]) {
    static int (*real_execve)(const char *, char *const[], char *const[]) = NULL;
    if (real_execve == NULL) {
        real_execve = (int (*)(const char *, char *const[], char *const[]))dlsym(RTLD_NEXT, "execve");
    }
    char mapped[PATH_MAX];
    return real_execve(p23_map_path(pathname, mapped, sizeof mapped), argv, envp);
}

/// 兼容 glibc/程序直接调用的 execv；同样只重映射固定辅助程序前缀。
int execv(const char *pathname, char *const argv[]) {
    static int (*real_execv)(const char *, char *const[]) = NULL;
    if (real_execv == NULL) {
        real_execv = (int (*)(const char *, char *const[]))dlsym(RTLD_NEXT, "execv");
    }
    char mapped[PATH_MAX];
    return real_execv(p23_map_path(pathname, mapped, sizeof mapped), argv);
}

/// Weston libexec 使用可变参数 execl 启动辅助程序；收集 argv 后委托 execv 映射路径。
int execl(const char *pathname, const char *arg, ...) {
    char *argv[64];
    size_t index = 0;
    argv[index++] = (char *)arg;
    va_list args;
    va_start(args, arg);
    while (index < sizeof(argv) / sizeof(argv[0]) - 1) {
        char *next = va_arg(args, char *);
        argv[index++] = next;
        if (next == NULL) {
            break;
        }
    }
    va_end(args);
    argv[sizeof(argv) / sizeof(argv[0]) - 1] = NULL;
    return execv(pathname, argv);
}

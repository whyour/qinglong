#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <openssl/evp.h>
#include <signal.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef QL_SIGNAL_RTMIN
#define QL_SIGNAL_RTMIN SIGRTMIN
#endif

extern char **environ;

/* Linux candidate: same permit, detached log drain and receipt protocol as
 * cron-command.py. Unsupported inputs use that implementation before launch. */
static void fail(const char *message) {
  dprintf(2, "[scheduler] %s: %s\n", message, strerror(errno));
  exit(1);
}

static int write_all(int fd, const void *data, size_t size) {
  const char *p = data;
  while (size) {
    ssize_t n = write(fd, p, size);
    if (n < 0 && errno == EINTR)
      continue;
    if (n <= 0)
      return -1;
    p += n;
    size -= (size_t)n;
  }
  return 0;
}

static ssize_t read_retry(int fd, void *data, size_t size) {
  ssize_t n;
  do {
    n = read(fd, data, size);
  } while (n < 0 && errno == EINTR);
  return n;
}

static void close_except(int a, int b, int c) {
  DIR *directory = opendir("/proc/self/fd");
  if (!directory)
    fail("Could not enumerate descriptors");
  struct dirent *entry;
  while ((entry = readdir(directory))) {
    if (entry->d_name[0] == '.')
      continue;
    int fd = atoi(entry->d_name);
    if (fd != a && fd != b && fd != c && fd != dirfd(directory))
      close(fd);
  }
  closedir(directory);
}

static int wait_child(pid_t pid) {
  int status;
  while (waitpid(pid, &status, 0) < 0) {
    if (errno != EINTR)
      fail("Could not wait for command");
  }
  return status;
}

static long long now_ms(void) {
  struct timespec t;
  if (clock_gettime(CLOCK_REALTIME, &t))
    fail("Could not read time");
  return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int sync_directory(const char *path) {
  int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
  if (fd < 0)
    return -1;
  int result = fsync(fd), saved = errno;
  close(fd);
  errno = saved;
  return result;
}

static int make_directory(char *path) {
  for (char *p = path + 1;; p++) {
    if (*p != '/' && *p)
      continue;
    char saved = *p;
    *p = 0;
    int result = mkdir(path, 0700), error = errno;
    *p = saved;
    if (result && error != EEXIST) {
      errno = error;
      return -1;
    }
    if (!saved)
      return 0;
  }
}

static int private_file(const char *prefix, char *name, size_t capacity) {
  for (int attempt = 0; attempt < 100; attempt++) {
    unsigned char random[8];
    size_t count = 0;
    while (count < sizeof(random)) {
      ssize_t n = getrandom(random + count, sizeof(random) - count, 0);
      if (n < 0 && errno == EINTR)
        continue;
      if (n <= 0)
        return -1;
      count += (size_t)n;
    }
    char hex[17];
    for (size_t i = 0; i < sizeof(random); i++)
      sprintf(hex + i * 2, "%02x", random[i]);
    if (snprintf(name, capacity, "%s%s", prefix, hex) >= (int)capacity) {
      errno = ENAMETOOLONG;
      return -1;
    }
    int fd = open(name, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd >= 0 || errno != EEXIST)
      return fd;
  }
  errno = EEXIST;
  return -1;
}

static int publish_receipt(const char *marker, const char *receipt,
                           const char *result, long long finished,
                           const char *checksum) {
  char directory[PATH_MAX], parent[PATH_MAX], prefix[PATH_MAX], name[PATH_MAX];
  if (strlen(marker) >= sizeof(directory)) {
    errno = ENAMETOOLONG;
    return -1;
  }
  strcpy(directory, marker);
  char *slash = strrchr(directory, '/');
  if (!slash || slash == directory) {
    errno = EINVAL;
    return -1;
  }
  *slash = 0;
  const char *base = strrchr(marker, '/') + 1;
  strcpy(parent, directory);
  slash = strrchr(parent, '/');
  if (slash == parent)
    slash[1] = 0;
  else if (slash)
    *slash = 0;
  else
    strcpy(parent, ".");
  if (make_directory(directory))
    return -1;
  if (snprintf(prefix, sizeof(prefix), "%s/.pending.%s.full-%s-%lld-%s-",
               directory, base, result, finished,
               checksum) >= (int)sizeof(prefix)) {
    errno = ENAMETOOLONG;
    return -1;
  }
  int fd = private_file(prefix, name, sizeof(name));
  if (fd < 0)
    return -1;
  if (close(fd) || sync_directory(directory) || sync_directory(parent))
    return -1;
  struct statvfs space;
  if (statvfs(directory, &space))
    return -1;
  if (!space.f_bavail)
    return 0;
  fd = private_file(prefix, name, sizeof(name));
  if (fd < 0)
    return errno == ENOSPC || errno == EDQUOT ? 0 : -1;
  int error = 0;
  if (write_all(fd, receipt, strlen(receipt)) || fsync(fd))
    error = errno;
  if (close(fd) && !error)
    error = errno;
  if (error) {
    errno = error;
    return error == ENOSPC || error == EDQUOT ? 0 : -1;
  }
  if (link(name, marker) && errno != ENOENT && errno != EEXIST) {
    return errno == ENOSPC || errno == EDQUOT ? 0 : -1;
  }
  /* The full pending filename is itself recovery evidence, including when the
   * canonical marker already exists or the recovery worker consumes this file.
   */
  return sync_directory(directory);
}

static const char *signal_name(int number, char *fallback, size_t capacity) {
  static const char *names[] = {
      NULL,      "SIGHUP",  "SIGINT",    "SIGQUIT", "SIGILL",    "SIGTRAP",
      "SIGABRT", "SIGBUS",  "SIGFPE",    "SIGKILL", "SIGUSR1",   "SIGSEGV",
      "SIGUSR2", "SIGPIPE", "SIGALRM",   "SIGTERM", "SIGSTKFLT", "SIGCHLD",
      "SIGCONT", "SIGSTOP", "SIGTSTP",   "SIGTTIN", "SIGTTOU",   "SIGURG",
      "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH",  "SIGIO",
      "SIGPWR",  "SIGSYS"};
  if (number > 0 && number < (int)(sizeof(names) / sizeof(names[0])))
    return names[number];
  /* Match the target Python/libc ABI; a cross-libc static test build overrides
   * QL_SIGNAL_RTMIN because musl and glibc reserve different thread signals. */
  if (number == QL_SIGNAL_RTMIN)
    return "SIGRTMIN";
  if (number == SIGRTMAX)
    return "SIGRTMAX";
  snprintf(fallback, capacity, "SIG%d", number);
  return fallback;
}

static void python_fallback(int argc, char **argv) {
  char **args = calloc((size_t)argc + 3, sizeof(char *));
  if (!args)
    fail("Could not allocate fallback arguments");
  args[0] = "python3";
  args[1] = "-I";
  args[2] = "-S";
  for (int i = 1; i < argc; i++)
    args[i + 2] = argv[i];
  execvp(args[0], args);
  fail("Could not start compatible supervisor");
}

static int start_relay(int source, const char *log_path) {
  int notification[2];
  if (pipe(notification))
    fail("Could not create log handshake");
  pid_t intermediate = fork();
  if (intermediate < 0)
    fail("Could not start command log relay");
  if (!intermediate) {
    close(notification[0]);
    if (setsid() < 0)
      _exit(1);
    pid_t child = fork();
    if (child < 0)
      _exit(1);
    if (child)
      _exit(0);
    close_except(source, notification[1], 2);
    if (write_all(notification[1], "R", 1))
      _exit(1);
    int destination = open(log_path, O_WRONLY | O_CREAT | O_APPEND, 0666);
    if (destination < 0)
      dprintf(2, "[scheduler] Could not write command log: %s\n",
              strerror(errno));
    char buffer[65536];
    ssize_t count;
    while ((count = read_retry(source, buffer, sizeof(buffer))) > 0) {
      if (destination >= 0 && write_all(destination, buffer, (size_t)count)) {
        dprintf(2, "[scheduler] Could not write command log: %s\n",
                strerror(errno));
        close(destination);
        destination = -1;
      }
    }
    if (destination >= 0 && close(destination))
      dprintf(2, "[scheduler] Could not write command log: %s\n",
              strerror(errno));
    close(source);
    if (!count)
      write_all(notification[1], "D", 1);
    _exit(count < 0 ? 1 : 0);
  }
  close(notification[1]);
  close(source);
  wait_child(intermediate);
  char ready;
  if (read_retry(notification[0], &ready, 1) != 1 || ready != 'R')
    fail("Could not start command log relay");
  return notification[0];
}

static void spawn_check(int error) {
  if (error) {
    errno = error;
    fail("Could not prepare command launch");
  }
}

static pid_t spawn_command(char *command_text, int output) {
  posix_spawn_file_actions_t actions;
  posix_spawnattr_t attributes;
  spawn_check(posix_spawn_file_actions_init(&actions));
  spawn_check(posix_spawnattr_init(&attributes));
  spawn_check(posix_spawn_file_actions_adddup2(&actions, output, 1));
  spawn_check(posix_spawn_file_actions_adddup2(&actions, output, 2));
  DIR *directory = opendir("/proc/self/fd");
  if (!directory)
    fail("Could not enumerate command descriptors");
  struct dirent *entry;
  while ((entry = readdir(directory))) {
    if (entry->d_name[0] == '.')
      continue;
    int fd = atoi(entry->d_name);
    if (fd >= 3 && fd != dirfd(directory))
      spawn_check(posix_spawn_file_actions_addclose(&actions, fd));
  }
  closedir(directory);
  sigset_t defaults;
  sigemptyset(&defaults);
  sigaddset(&defaults, SIGPIPE);
  sigaddset(&defaults, SIGXFSZ);
  spawn_check(posix_spawnattr_setsigdefault(&attributes, &defaults));
  spawn_check(posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSIGDEF));
  char *arguments[] = {"/bin/bash", "-c", command_text, NULL};
  pid_t pid;
  int error =
      posix_spawn(&pid, "/bin/bash", &actions, &attributes, arguments, environ);
  posix_spawn_file_actions_destroy(&actions);
  posix_spawnattr_destroy(&attributes);
  spawn_check(error);
  return pid;
}

int main(int argc, char **argv) {
  if (argc < 9)
    return 125;
  /* argv: Python fallback path, command, owner, marker, Node, reporter,
   * options. */
  int option = 7;
  bool telemetry = !strcmp(argv[option], "report-start");
  if (telemetry)
    option++;
  const char *trigger = getenv("QL_TRIGGER_ID");
  if (!trigger || strlen(trigger) > 200 || argc != option + 2 ||
      strcmp(argv[option], "log-output"))
    python_fallback(argc, argv);
  for (const unsigned char *p = (const unsigned char *)trigger; *p; p++) {
    if (*p < 32 || *p > 126 || *p == '"' || *p == '\\')
      python_fallback(argc, argv);
  }
  signal(SIGPIPE, SIG_IGN);
  signal(SIGXFSZ, SIG_IGN);
  char permit[5];
  size_t used = 0;
  ssize_t count;
  while (used < sizeof(permit) &&
         (count = read_retry(0, permit + used, sizeof(permit) - used)) > 0)
    used += (size_t)count;
  if (used != 4 || memcmp(permit, "run\n", 4)) {
    /* The compatibility process must see EOF, never a suffix that could look
     * like a fresh permit after a malformed prefix. */
    char discard[256];
    while (read_retry(0, discard, sizeof(discard)) > 0) {
    }
    python_fallback(argc, argv);
  }
  close(0);
  /* Keep fd 0 occupied: log pipes must never alias the child's stdin. */
  if (open("/dev/null", O_RDONLY) != 0)
    fail("Could not open command input");
  int output[2];
  if (pipe(output))
    fail("Could not create command log pipe");
  int drained = start_relay(output[0], argv[option + 1]);
  if (prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0))
    fail("Could not supervise command descendants");
  /* Like the Python implementation, publish start telemetry after exec has
   * succeeded, not while the forked child is still waiting to be scheduled. */
  pid_t command = spawn_command(argv[2], output[1]);
  close(output[1]);
  if (telemetry) {
    dprintf(3, "%lld", now_ms());
    close(3);
  }
  int status = wait_child(command);
  for (;;) {
    pid_t child = waitpid(-1, NULL, 0);
    if (child >= 0 || errno == EINTR)
      continue;
    if (errno != ECHILD)
      fail("Could not reap command descendants");
    break;
  }
  char done;
  if (read_retry(drained, &done, 1) != 1 || done != 'D')
    fail("Command log relay ended before draining output");
  close(drained);
  long long finished = now_ms();
  int sig = WIFSIGNALED(status) ? WTERMSIG(status) : 0;
  int code = WIFEXITED(status) ? WEXITSTATUS(status) : 1;
  char fallback[32], code_json[16], signal_json[48], fields[512], receipt[512],
      checksum[65];
  const char *signame =
      sig ? signal_name(sig, fallback, sizeof(fallback)) : NULL;
  if (sig)
    strcpy(code_json, "null");
  else
    snprintf(code_json, sizeof(code_json), "%d", code);
  if (sig)
    snprintf(signal_json, sizeof(signal_json), "\"%s\"", signame);
  else
    strcpy(signal_json, "null");
  snprintf(fields, sizeof(fields), "[\"%s\",%s,%s,%lld]", trigger, code_json,
           signal_json, finished);
  unsigned char hash[EVP_MAX_MD_SIZE];
  unsigned int length;
  if (!EVP_Digest(fields, strlen(fields), hash, &length, EVP_sha256(), NULL) ||
      length != 32)
    fail("Could not checksum receipt");
  for (size_t i = 0; i < 32; i++)
    sprintf(checksum + 2 * i, "%02x", hash[i]);
  snprintf(receipt, sizeof(receipt),
           "{\"code\":%s,\"signal\":%s,\"time\":%lld,\"version\":1,"
           "\"checksum\":\"%s\"}",
           code_json, signal_json, finished, checksum);
  bool needs_report =
      *argv[4] && publish_receipt(argv[4], receipt, sig ? signame : code_json,
                                  finished, checksum);
  if (needs_report)
    dprintf(2, "[scheduler] Could not save command exit: %s\n",
            strerror(errno));
  if (needs_report || getppid() != (pid_t)strtol(argv[3], NULL, 10)) {
    for (;;) {
      pid_t reporter = fork();
      if (reporter < 0)
        fail("Could not report command exit");
      if (!reporter) {
        unsetenv("NODE_OPTIONS");
        execl(argv[5], argv[5], argv[6], receipt, (char *)NULL);
        _exit(127);
      }
      int reported = wait_child(reporter);
      if (!needs_report || !WIFEXITED(reported) || WEXITSTATUS(reported) != 75)
        break;
      sleep(2);
    }
  }
  if (sig) {
    if (sig != SIGKILL && sig != SIGSTOP)
      signal(sig, SIG_DFL);
    kill(getpid(), sig);
  }
  return code;
}

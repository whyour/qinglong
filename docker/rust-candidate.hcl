variable "SOURCE_COMMIT" {}
variable "SOURCE_BRANCH" {}
variable "SOURCE_REPO" {}
variable "PLATFORM" {}
variable "LIBC" {}
variable "TARGET_NAME" {}
variable "NATIVE_DIR" {}

group "default" {
  targets = ["candidate", "rollback", "upgrade"]
}

target "platform" {
  context = "."
  platforms = [PLATFORM]
  args = {
    SOURCE_COMMIT = SOURCE_COMMIT
  }
}

target "script-runtime" {
  inherits = ["platform"]
  dockerfile = LIBC == "glibc" ? "docker/Dockerfile.debian" : "docker/Dockerfile"
  args = {
    QL_URL = SOURCE_REPO
    QL_BRANCH = SOURCE_BRANCH
  }
}

target "native" {
  inherits = ["platform"]
  contexts = {
    panel = "target:script-runtime"
    rustbin = NATIVE_DIR
  }
}

target "candidate" {
  inherits = ["native"]
  dockerfile = "docker/Dockerfile.rust"
  args = {
    PANEL_HOME = LIBC == "glibc" ? "/home/qinglong" : "/root"
    PANEL_USER = LIBC == "glibc" ? "qinglong" : "root"
  }
  tags = ["ql-rust-check:${TARGET_NAME}-${SOURCE_COMMIT}"]
  output = ["type=docker,dest=./candidate.tar"]
}

target "rollback" {
  inherits = ["native"]
  dockerfile = "docker/Dockerfile.rollback"
  args = {
    TARGET_NAME = TARGET_NAME
    LIBC = LIBC
  }
  tags = ["ql-rust-rollback:${TARGET_NAME}-${SOURCE_COMMIT}"]
  output = ["type=docker,dest=./rollback.tar"]
}

target "upgrade" {
  inherits = ["native"]
  dockerfile = "docker/Dockerfile.upgrade-native"
  args = {
    BASE_IMAGE = "panel"
  }
  output = ["type=local,dest=./candidate/upgrade"]
}

# CentOS Stream 9 with systemd as PID 1, for the install tests
# (install_test.ts): the smallest of the four, with tar and OpenSSL alone.
FROM quay.io/centos/centos:stream9@sha256:b33c02027732769fe042ef2c4b9ae7ba3f60bd9c04cc4bc0bae4ab99b25c9da9
RUN dnf -y install systemd openssl tar shadow-utils \
  && dnf clean all
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]

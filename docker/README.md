# Files for the Docker image

- `chromium-policy.json` switches off what Chromium would do on its own, such as contacting Google or
  allowing downloads.
- `seccomp.json` is Docker's default seccomp profile from
  [moby/profiles](https://github.com/moby/profiles/blob/main/seccomp/default.json), licensed under the
  [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0). Changed: one entry added that allows
  `clone`, `unshare` and `chroot`, which Chromium needs for its sandbox.

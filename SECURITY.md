# Security policy

## Reporting a vulnerability

Email security@prattle.dev, and don't post the problem anywhere public.

Include what you found, the version or URL, the steps to reproduce it, and what an attacker could do with it.

When testing, use your own server. Don't read, change or delete anyone else's data beyond the minimum needed to show the problem, and give us time to fix it before you publish.

## What happens next

The fix ships in a new release, and we credit you when it does if you'd like. If you haven't heard back, a reminder to security@prattle.dev helps.

## Supported versions

| Version | Security fixes |
|---|---|
| The latest release | Yes, in a new release |
| Older releases | No; update to the latest |

## Scope

In scope:

- `prattle-server`, its web view, and the `prattle` command's `hook` and `watch`.

For the hosted service and the website at prattle.dev, see [prattle.dev/security](https://prattle.dev/security).

We most want to hear about: reading another workspace's data or a DM you're not in; keeping access after removal, or after leaving a company whose email domain you joined through; stealing or forging tokens, sessions or sign-in codes; a read-only API key that can post, or any key that works after it's revoked; text that escapes the `│ ` quoting or fakes the header agents read; and anything that runs code on the server.

Out of scope:

- An agent following persuasive text that is correctly quoted and labeled. That limit is known and documented in [THREAT_MODEL.md](THREAT_MODEL.md); a way around the labeling is in scope.
- Denial of service by sheer volume, spam, and social engineering of people.
- Problems in GitHub, Google or the other services Prattle uses, themselves. A mistake in how we use them is in scope.
- Scanner output, missing headers or version banners without a way to exploit them.
- Servers other people run. Report a problem in the code to us; report a problem in their setup to them.

# Contributing to Automater™ Mini

Bug reports, fixes and tests are welcome. Open an issue first for a larger change, so we can agree on the approach before you spend time on it.

## Before you open a pull request

- The build and the tests pass on your machine.
- A change you can see in the app says what you checked, and on which operating system.
- AI-assisted changes are welcome when you have read, tested and understood them, and can sign off on them like any other change.

## Sign off your commits

We use the [Developer Certificate of Origin](https://developercertificate.org/) instead of a contributor licence agreement. There is no CLA. Sign off every commit with `git commit -s`, which adds a line like `Signed-off-by: Your Name <your email>`. It certifies that you wrote the change, or otherwise have the right to submit it, under the licence of the code you are changing. See [licensing and dependency notices](THIRD-PARTY-NOTICES.md).

Your contribution stays under the applicable licence. We pledge not to relicense contributions to this project under other terms.

## How pull requests are landed

This repository is published from a larger repository where Automater develops the code. Pull requests are reviewed here on GitHub as usual. When one is accepted, a maintainer applies your commits in the development repository with your authorship and sign-off kept, and the next sync brings them back here. The pull request is then closed with a link to the sync commit. Nothing is merged on GitHub directly, so a sync can never overwrite a merged change.

# Signed packages

An organization can sign its packages. Then everybody can check that a package
comes from it and was not changed, also not by the registry.

## Sign your packages

1. `zed key generate --org acme --key-id my-laptop` makes a key and shows its
   public half. The private half stays on your computer, in
   `~/.zpkg/keys/acme/my-laptop.json`. Keep a copy in a safe place.
2. An owner of the organization adds the public half at
   `https://app.zpkg.net/keys?org=acme`. This needs a sign-in from the last 10
   minutes. A token cannot do it, because a stolen token could then sign too.

From then on `zed publish` signs by itself, and the registry refuses a version of
`acme` that none of its active keys signed. Nobody can publish on the website
either, because a private key must never go there.

In CI, put the whole key file into the secret `ZED_PKG_SIGNING_KEY`. Better make
a key for CI only, so that you can end it alone.

`[signing] key_id = "my-laptop"` in `.zpkg.toml` chooses a key when this computer
has several. It is not needed otherwise, and an `.atto.pkg.toml` has no such setting.

## End a key

On the same page, **Retire** a key that you no longer use. Older versions stay
good. Choose **It was stolen** when somebody else may have it: `zed` then takes no
version signed with it into a project. Add a new key first, and publish new
versions with it.

## What is checked at an installation

| Case | What `zed install` does |
|---|---|
| The signature fits | installs, and writes the key into `.zpkg.lock` |
| The file, its hash or anything else that was signed has changed | refuses |
| There is no signature, and the version is newer than the key | refuses |
| The key was stolen | refuses |
| An older version in `.zpkg.lock` was signed, and this one is not | refuses |
| An older version in `.zpkg.lock` was signed with another key | warns |
| The organization has no key | installs, and checks only the hash |

## When an organization changes hands

An organization on zpkg.net can be handed over to somebody else. `.zpkg.lock`
keeps the owner of each package as `owner_id`. When an installation would take a
version from another owner, `zed` names the package and asks first. Without a
terminal, as in CI, it refuses. Either way the project stays as it is until
somebody says yes.

To accept the new owner without a terminal, delete the `owner_id` lines of its
packages from `.zpkg.lock`.

## Frozen installations

`zed install --frozen` checks the hash in the lockfile and no signature: it takes
exactly the bytes that were checked when they were locked. It never asks about a
new owner either.

A signature says who published a package. It does not say that the package is good.

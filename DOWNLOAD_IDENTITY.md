# Optional download identity

Set `ZPKG_DOWNLOAD_IDENTITY=1` to let the Zed registry apply the CLI
download allowance across changes of network. The first eligible download
creates a random Ed25519 key in the default user store (normally
`~/.zpkg/identity/download-v1.key`, even with a custom project store).
Keep this file private and out of shared caches. The registry can link
signed downloads to each other by public key. It receives no private key.

Unset the variable to stop sending proofs. Delete that file to reset the
identity. The feature is off by default. If the key is unavailable the CLI
continues anonymously. No account or publishing key is involved.

Only direct HTTPS artifact GETs without a query on zpkg.net,
registry.zpkg.net and cdn.zpkg.net qualify. A redirect restarts the GET
without the proof under the existing redirect policy. Other mirrors,
package metadata, native clients and uploads are unchanged.

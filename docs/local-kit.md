# Clarity local planning kit

For private use on x86-64 Linux with glibc 2.34 or newer, libgcc and Python 3.10 or newer. This development build includes the Clarity CLI and CUE. Local interviews run offline without a provider or a Rust installation.

After extracting the archive, open the `clarity-local` directory.

```sh
sha256sum -c SHA256SUMS
./clarity plan --output "$HOME/my-first-plan"
```

Choose a new output directory. Each of the 17 prompts accepts a single line. Enter `/pause` to save your place. If you close the terminal, use the saved session ID to continue.

```sh
./clarity sessions list
./clarity plan --resume SESSION_ID --output "$HOME/my-first-plan"
```

To change one saved answer, use the following command. It lists the questions, saves a separate session and leaves the original intact.

```sh
./clarity plan --resume SESSION_ID --revise --output "$HOME/my-revised-plan"
```

The output folder contains a draft plan, requirements, a proposed implementation task and a text assessment. Use `./clarity review "$HOME/my-first-plan"` to compare it with the live session. Exit 4 means release review is pending. No approval or external issue is created.

The CLI keeps plaintext sessions under `$XDG_DATA_HOME/clarity/fjall` or `$HOME/.local/share/clarity/fjall`. Set `CLARITY_FJALL_ROOT` to use a specific private database directory. Keep that location consistent across commands. Omit credentials and personal data. For a backup, close Clarity first and copy the entire database directory and any saved plan folders. No database or interview answers are included in this kit.

See [the guide](docs/dogfooding.md) for scoring and review details. In this kit use `./clarity`, `./clarity plan` and `./clarity review` for the binary and the two scripts. The build and developer test commands in the guide require the source checkout.

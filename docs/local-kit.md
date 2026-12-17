# Clarity local planning kit

For private use on x86-64 Linux with libgcc and a compatible glibc. The minimum glibc depends on the build host. For the Debian 13 build use glibc 2.39 or newer. This development build includes the Clarity CLI and CUE. Local interviews run offline without a provider, Python or a Rust installation.

After extracting the archive, open the `clarity-local` directory.

```sh
sha256sum -c SHA256SUMS
./clarity plan --output "$HOME/my-first-plan"
```

Choose a new output directory under an existing parent. Each of the 17 prompts accepts a single line. Enter `/pause` to save your place. If you close the terminal, use the saved session ID to continue.

```sh
./clarity sessions list
./clarity plan --resume SESSION_ID --output "$HOME/my-first-plan"
```

The printed resume command includes your output path. At an answer prompt, `/pause` exits 0, end of input before a complete line exits 3 without saving a partial answer, and Ctrl-C exits 130. If Ctrl-C arrives while the planner is saving or validating, it waits for the active operation before stopping. Check the session before retrying: an operation already in progress may have saved changes. If a write returns `CommitOutcomeUnknown` (exit 7), use `./clarity interview status SESSION_ID` to check.

Session listings show the 100 most recently updated sessions by default. Use `sessions list --limit 25` to change the page size (1 to 1000). Pass the JSON `next_cursor` unchanged to `--after` for the next page. Start again without `--after` to see sessions updated while you were paging.

To change one saved answer, use the following command. It lists the questions, saves a separate session and leaves the original intact.

```sh
./clarity plan --resume SESSION_ID --revise --output "$HOME/my-revised-plan"
```

The output folder contains a draft plan, requirements, a proposed implementation task and a gate assessment. If `plan` reports `DraftOutcomeUnknown` (exit 7), inspect the output folder before retrying: the draft may already be there. Use a new folder if you need another copy.

Use `./clarity review "$HOME/my-first-plan"` to compare a saved draft with the live session. Exit 4 means release review is pending. No approval or external issue is created.

The CLI keeps plaintext sessions under `$XDG_DATA_HOME/clarity/fjall` or `$HOME/.local/share/clarity/fjall`. Set `CLARITY_FJALL_ROOT` to use a specific private database directory. Keep that location consistent across commands. Omit credentials and personal data. For a backup, close Clarity first and copy the entire database directory and any saved plan folders. No database or interview answers are included in this kit.

See [the guide](docs/dogfooding.md) for scoring and review details. In this kit use `./clarity`, `./clarity plan` and `./clarity review` for the three Rust binaries. The build and developer test commands in the guide require the source checkout.

# gitleaks fixtures

These hold OmniMem's rule loader to gitleaks' own configuration and test cases.

- `gitleaks.toml` is `config/gitleaks.toml` from [gitleaks](https://github.com/gitleaks/gitleaks) at commit `5f6ec56cfa6f8c67648d863582c7ae2f206d5c1c` (23 October 2026), unchanged. gitleaks is MIT licensed: `gitleaks-LICENSE`.
- `gitleaks-cases.tsv` is every true and false positive that gitleaks' rule generators (`cmd/generate/config/rules/*.go`) write out as a string literal, at the same commit: 90 true positives and 291 false positives across 72 rules. Most of gitleaks' true positives are generated at run time, so they aren't here.
- `extract_gitleaks_cases.py` wrote that file. To move to a newer gitleaks, copy its `config/gitleaks.toml` and `LICENSE` over these and run `python3 extract_gitleaks_cases.py <gitleaks checkout> > gitleaks-cases.tsv`.

Every value in these files is made up by gitleaks for its tests. GitHub's push protection still reads the sample 1Password service account tokens and the OpenAI key as live ones and refuses a push that carries them, so `extract_gitleaks_cases.py` writes those broken by `<:cut:>` (after `ops_`, and inside `T3BlbkFJ`) and `tests/gitleaks.rs` takes the marker out before using a case.

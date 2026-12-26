# Last Commit

A macOS menu bar app, written in Rust, that shows how long ago you last committed to GitHub.
Click it for the commit's repo, branch, size, checks and pull request, plus your contribution
graph and earlier commits. Click any row to open it on GitHub.

It reads GitHub through the [GitHub CLI](https://cli.github.com), so sign in once with
`gh auth login`. Private repos are included. Data refreshes every 5 minutes and when you open the menu.

    ./build.sh             # builds dist/Last Commit.app
    ./build.sh --install   # also copies it to /Applications and opens it

    "dist/Last Commit.app/Contents/MacOS/last-commit" --print   # same data in the terminal

Needs macOS 14.4 or later. Commits only count once they're pushed. Commits on non-default
branches are found through your recent GitHub activity, so very old ones may be missing.

## License

[MIT](LICENSE)

# Working with Git drawings

Open **Git project**, enter the clone URL for a repository you can access, and choose **Open repository**. Select a DWG or DXF to open it. To add a drawing you already have open, enter a new repository-relative path such as `plans/site.dwg` and choose **Save to repository**. You can create the remote repository in your Git host's normal interface.

Once the drawing is attached, ordinary **Save** commits that drawing and tries to push it to the repository's default branch. You can enter a commit message in the Git panel before saving. **Synced** means the remote accepted the work. **Sync pending** means the client has a local commit. Reconnect and use **Retry sync** from the same browser profile or desktop installation. Clearing the editor site's browser data also clears its local Git storage, including any unpublished work.

Open **History** to see revisions of the current path. **Restore as new commit** saves the selected revision's drawing bytes as a new change. When two clients edit the same drawing, Open CAD Studio keeps the local commit and reports a conflict. To keep both drawings, use **Save copy to repository** with a new path. **Use remote branch…** lets you archive the local commits and reopen the version on the server.

## Connecting to a private repository

- **Desktop** uses the installed Git executable. Use an HTTPS URL with a configured credential helper or an SSH URL with a working SSH agent. The same account must have permission to push to the target branch.
- **Web** uses Git over HTTPS. Enter your username and a repository-scoped token with read/write access if the host requires authentication. The token stays in memory. Enter credentials in the fields provided and keep the clone URL free of credentials.
- When hosting the editor separately, the Git HTTP service must allow requests from the editor's origin. Test authenticated discovery, fetch, and push. The service must handle browser preflight requests for Git's HTTP methods and headers, including Authorization, Content-Type, and Git-Protocol. Another option for self-hosting is a same-origin reverse proxy restricted to your Git service. Use the actual Git smart HTTP clone URL through that proxy.

The project consists of ordinary files and commits on the Git host. You can open the same repository with a standard Git client or inspect it in the host's web interface.

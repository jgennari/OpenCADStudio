# Project Hosts

Open a drawing directly from an Open CAD Studio project host in the desktop
editor or the browser editor. On Start or in the application menu, select
**Open from Project Host…**. In the picker, enter the server's HTTP or HTTPS
base URL, including any deployment path prefix, and select **Connect**.
For example, `https://cad.example/team` uses
`https://cad.example/team/api/v1`. Don't append `/api/v1` yourself.

If the host requires a bearer token, enter it in the masked token field before
connecting. The editor remembers up to eight successfully connected URLs,
most recent first. It never stores tokens in preferences, and changing hosts
clears the credentials. Use HTTPS when sending a token over a network.

Select a project and a DWG or DXF drawing to open. You can also create a
project from the picker. To put the current drawing on a host for the first
time, select **Save to Project Host…**, choose a project, and supply a relative
drawing path such as `plans/ground-floor.dwg`. This action only creates new
files. It cannot overwrite a drawing that already exists.

Once a drawing has been opened from or saved to a host, **Save** (Ctrl+S or
`QSAVE`) sends edits back to that same project and path. If you connected to
a different host in the meantime, reconnect to the drawing's host before
saving. A drawing is marked clean only after the server acknowledges the
saved version, and edits made during a save remain unsaved. If the server
has a newer version, the editor keeps your changes and refuses to overwrite
it. Save to a new project path to make a copy, or review the server's revisions
in **Project History** from the picker or the tracked drawing's chrome.

Project History opens the host's companion website. The editor does not send
your token in the history URL. Drawings saved to the host are standalone.
The picker does not upload related files such as Xrefs, images, or fonts.

## Browser server setup

The [OpenCAD Project Server](https://github.com/jgennari/opencad-project-server)
implements this API and can run on a different machine from the editor.

A cross-origin project host must explicitly allow the web editor's origin.
Allow GET, POST, PUT and preflight OPTIONS with the `Authorization`,
`Content-Type`, `If-Match`, and `If-None-Match` request headers, and expose
`ETag` on file responses. Browsers enforce mixed-content restrictions, so
serve the host over HTTPS when using a remotely hosted HTTPS editor.

# checkgate-go

A small, dependency-free Go client for the [Checkgate](https://github.com/checkgate-sh/checkgate)
REST API. It backs the [Terraform provider](../terraform-provider-checkgate) and
the [Kubernetes operator](../kubernetes-operator), and is usable on its own for any
automation that manages Checkgate flags and segments.

```go
import checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"

c, _ := checkgate.NewClient("https://flags.example.com", token) // a read_write personal access token

flag, err := c.CreateFlag(ctx, envID, &checkgate.Flag{
    Key:          "new-homepage",
    IsEnabled:    true,
    FlagType:     "boolean",
    DefaultValue: json.RawMessage("true"),
})

if _, err := c.UpdateFlag(ctx, envID, "new-homepage", flag); err == checkgate.ErrApprovalRequired {
    // the environment requires review — the change was queued, not applied
}
```

## Surface

- **Flags**: `GetFlag`, `CreateFlag`, `UpdateFlag` (partial — empty fields are
  left unchanged), `ReplaceFlag` (sets every field, clearing what is empty),
  `DeleteFlag`
- **Change requests**: `ListChangeRequests` (by status), `CancelChangeRequest`
  (withdraw a pending request), and `CreateFlagOrPropose` / `ReplaceFlagOrPropose`,
  which return the queued `*ChangeRequest` (ID, `RequestedBy`, stored patch) on
  `202` instead of `ErrApprovalRequired`
- **Segments**: `GetSegment`, `CreateSegment`, `UpdateSegment` (partial),
  `ReplaceSegment` (sets every field, clearing what is empty), `DeleteSegment`
- **Errors**: `*APIError` (carries the HTTP status), `NotFound(err)`, `ErrApprovalRequired`,
  `ErrResponseTooLarge`
- **Options**: `WithHTTPClient`, `WithUserAgent`

Redirects are never followed (also with `WithHTTPClient`, whose client is
copied, not modified): a `3xx` is returned as an `*APIError`, so the token is
never resent to the redirect target. A successful response body larger than
`MaxResponseBytes` (8 MiB) is refused with `ErrResponseTooLarge` instead of
being read into memory.

Auth is a Bearer token: a `read_write` personal access token. SDK keys are
limited to the SDK endpoints (stream, snapshot, impressions/events) and are
rejected here.
Polymorphic flag values (`default_value`, variant values, …) are `json.RawMessage`
so any of bool/string/int/JSON round-trips losslessly.

```bash
go test ./...   # httptest-based, no server required
```

package provider

import (
	"context"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/hashicorp/terraform-plugin-framework-jsontypes/jsontypes"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/provider"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	rschema "github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/hashicorp/terraform-plugin-go/tftypes"
)

// TestRealServerServiceToken runs the provider's own Configure, Create,
// Read, Update and Delete against a real Checkgate server, authenticated
// with a service-account token (v0.3.0), the way `terraform apply` calls
// them. Skipped unless test/e2e/run-real-server.sh prepared the server:
//
//	CHECKGATE_E2E_URL              server base URL
//	CHECKGATE_TOKEN                a read_write token of a service account with
//	                               the editor role in the project
//	CHECKGATE_E2E_ENV              an environment with no approval or protection
//	CHECKGATE_E2E_APPROVAL_ENV     an environment that requires approval
//	CHECKGATE_E2E_PROTECTED_ENV    a protected environment
//	CHECKGATE_E2E_LIMITED_TOKEN    a read_write token of a second service account
//	                               whose role holds flag.write but not
//	                               flag.write_protected
func TestRealServerServiceToken(t *testing.T) {
	url, token := os.Getenv("CHECKGATE_E2E_URL"), os.Getenv("CHECKGATE_TOKEN")
	open, approval, protected := os.Getenv("CHECKGATE_E2E_ENV"), os.Getenv("CHECKGATE_E2E_APPROVAL_ENV"), os.Getenv("CHECKGATE_E2E_PROTECTED_ENV")
	limited := os.Getenv("CHECKGATE_E2E_LIMITED_TOKEN")
	if url == "" || token == "" || open == "" || approval == "" || protected == "" || limited == "" {
		t.Skip("CHECKGATE_E2E_* not set; run test/e2e/run-real-server.sh")
	}
	if !strings.HasPrefix(token, "cgs_") {
		t.Fatalf("CHECKGATE_TOKEN must be a service-account token (cgs_…)")
	}
	ctx := context.Background()
	data := configureProvider(t, ctx, url)
	key := fmt.Sprintf("tf-sa-%d", time.Now().UnixNano())

	// Flags: create, read, update (replace), delete.
	flags := newFlag(t, ctx, data)
	desc := "managed by Terraform"
	created := flags.create(t, ctx, flagModel{
		Tags:          types.ListNull(types.StringType),
		EnvironmentID: types.StringValue(open), Key: types.StringValue(key),
		IsEnabled: types.BoolValue(true), RolloutPercentage: types.Int64Value(25),
		Description: types.StringValue(desc),
	})
	created.mustOK(t)
	got := flags.read(t, ctx, created.state).mustOK(t)
	if got.RolloutPercentage.ValueInt64() != 25 || got.Description.ValueString() != desc || got.ID.IsNull() {
		t.Fatalf("read back %+v", got)
	}
	changed := got
	changed.RolloutPercentage = types.Int64Value(60)
	changed.Description = types.StringNull() // removed from the configuration: cleared
	got = flags.update(t, ctx, flags.state(t, ctx, got), changed).mustOK(t)
	if got.RolloutPercentage.ValueInt64() != 60 || !got.Description.IsNull() {
		t.Fatalf("after update %+v", got)
	}
	flags.remove(t, ctx, flags.state(t, ctx, got)).mustOK(t)
	if gone := flags.read(t, ctx, flags.state(t, ctx, got)); !gone.removed {
		t.Fatalf("deleted flag still in state: %+v", gone)
	}

	// Segments.
	segs := newSegment(t, ctx, data)
	sk := key + "-seg"
	seg := segs.create(t, ctx, segmentModel{
		EnvironmentID: types.StringValue(open), Key: types.StringValue(sk), Name: types.StringValue("Beta"),
		Rules: jsontypes.NewNormalizedValue(`[{"attribute":"plan","operator":"equals","values":["pro"]}]`),
	})
	if seg.diags.HasError() {
		t.Fatalf("segment create: %v", seg.diags)
	}
	segs.remove(t, ctx, seg.state)

	// An environment that requires approval: the apply cannot complete; the
	// flag is untouched (the change waits for a person).
	inert := flags.create(t, ctx, flagModel{
		Tags:          types.ListNull(types.StringType),
		EnvironmentID: types.StringValue(approval), Key: types.StringValue(key + "-gated"),
		IsEnabled: types.BoolValue(false),
	}).mustOK(t)
	enabled := inert
	enabled.IsEnabled = types.BoolValue(true)
	res := flags.update(t, ctx, flags.state(t, ctx, inert), enabled)
	if !res.diags.HasError() || !strings.Contains(fmt.Sprint(res.diags), "requires approval") {
		t.Fatalf("update in an approval environment: %v", res.diags)
	}
	if cur := flags.read(t, ctx, flags.state(t, ctx, inert)).mustOK(t); cur.IsEnabled.ValueBool() {
		t.Fatal("the gated change was applied")
	}

	// A protected environment, as a second service account whose custom role
	// holds flag.write but not flag.write_protected: refused. The
	// service-account ceiling never adds what its role lacks.
	t.Setenv("CHECKGATE_TOKEN", limited)
	flags = newFlag(t, ctx, configureProvider(t, ctx, url))
	res = flags.create(t, ctx, flagModel{
		Tags:          types.ListNull(types.StringType),
		EnvironmentID: types.StringValue(protected), Key: types.StringValue(key + "-prot"),
		IsEnabled: types.BoolValue(false),
	})
	if !res.diags.HasError() || !strings.Contains(fmt.Sprint(res.diags), "403") {
		t.Fatalf("create in a protected environment: %v", res.diags)
	}
	// The same account writes where its role allows.
	flags.create(t, ctx, flagModel{
		Tags:          types.ListNull(types.StringType),
		EnvironmentID: types.StringValue(open), Key: types.StringValue(key + "-limited"),
		IsEnabled: types.BoolValue(false),
	}).mustOK(t)
}

// configureProvider runs the provider's Configure with server_url set and
// the token from CHECKGATE_TOKEN, as Terraform does, and returns the
// client it hands to resources.
func configureProvider(t *testing.T, ctx context.Context, url string) any {
	t.Helper()
	p := New("e2e")()
	var sresp provider.SchemaResponse
	p.Schema(ctx, provider.SchemaRequest{}, &sresp)
	raw := tftypes.NewValue(sresp.Schema.Type().TerraformType(ctx), map[string]tftypes.Value{
		"server_url": tftypes.NewValue(tftypes.String, url),
		"token":      tftypes.NewValue(tftypes.String, nil),
	})
	var resp provider.ConfigureResponse
	p.Configure(ctx, provider.ConfigureRequest{Config: tfsdk.Config{Schema: sresp.Schema, Raw: raw}}, &resp)
	if resp.Diagnostics.HasError() {
		t.Fatalf("configure: %v", resp.Diagnostics)
	}
	return resp.ResourceData
}

type outcome[M any] struct {
	model   M
	state   tfsdk.State
	diags   diag.Diagnostics
	removed bool
}

func (o outcome[M]) mustOK(t *testing.T) M {
	t.Helper()
	if o.diags.HasError() {
		t.Fatalf("%v", o.diags)
	}
	return o.model
}

// harness drives one resource type through the framework's interface.
type harness[M any] struct {
	r resource.Resource
	s rschema.Schema
}

func newHarness[M any](t *testing.T, ctx context.Context, r resource.Resource, data any) harness[M] {
	t.Helper()
	var sresp resource.SchemaResponse
	r.Schema(ctx, resource.SchemaRequest{}, &sresp)
	if c, ok := r.(resource.ResourceWithConfigure); ok {
		var cresp resource.ConfigureResponse
		c.Configure(ctx, resource.ConfigureRequest{ProviderData: data}, &cresp)
		if cresp.Diagnostics.HasError() {
			t.Fatalf("configure resource: %v", cresp.Diagnostics)
		}
	}
	return harness[M]{r: r, s: sresp.Schema}
}

func (h harness[M]) empty(ctx context.Context) tftypes.Value {
	return tftypes.NewValue(h.s.Type().TerraformType(ctx), nil)
}

func (h harness[M]) plan(t *testing.T, ctx context.Context, m M) tfsdk.Plan {
	t.Helper()
	p := tfsdk.Plan{Schema: h.s, Raw: h.empty(ctx)}
	if d := p.Set(ctx, &m); d.HasError() {
		t.Fatalf("plan: %v", d)
	}
	return p
}

func (h harness[M]) state(t *testing.T, ctx context.Context, m M) tfsdk.State {
	t.Helper()
	s := tfsdk.State{Schema: h.s, Raw: h.empty(ctx)}
	if d := s.Set(ctx, &m); d.HasError() {
		t.Fatalf("state: %v", d)
	}
	return s
}

func (h harness[M]) result(ctx context.Context, s tfsdk.State, d diag.Diagnostics) outcome[M] {
	out := outcome[M]{state: s, diags: d}
	if s.Raw.IsNull() {
		out.removed = true
		return out
	}
	out.diags.Append(s.Get(ctx, &out.model)...)
	return out
}

func (h harness[M]) create(t *testing.T, ctx context.Context, m M) outcome[M] {
	t.Helper()
	resp := resource.CreateResponse{State: tfsdk.State{Schema: h.s, Raw: h.empty(ctx)}}
	h.r.Create(ctx, resource.CreateRequest{Plan: h.plan(t, ctx, m)}, &resp)
	if resp.Diagnostics.HasError() {
		return outcome[M]{diags: resp.Diagnostics}
	}
	return h.result(ctx, resp.State, resp.Diagnostics)
}

func (h harness[M]) read(t *testing.T, ctx context.Context, s tfsdk.State) outcome[M] {
	t.Helper()
	resp := resource.ReadResponse{State: s}
	h.r.Read(ctx, resource.ReadRequest{State: s}, &resp)
	return h.result(ctx, resp.State, resp.Diagnostics)
}

func (h harness[M]) update(t *testing.T, ctx context.Context, s tfsdk.State, m M) outcome[M] {
	t.Helper()
	resp := resource.UpdateResponse{State: s}
	h.r.Update(ctx, resource.UpdateRequest{Plan: h.plan(t, ctx, m), State: s}, &resp)
	if resp.Diagnostics.HasError() {
		return outcome[M]{diags: resp.Diagnostics}
	}
	return h.result(ctx, resp.State, resp.Diagnostics)
}

func (h harness[M]) remove(t *testing.T, ctx context.Context, s tfsdk.State) outcome[M] {
	t.Helper()
	resp := resource.DeleteResponse{State: s}
	h.r.Delete(ctx, resource.DeleteRequest{State: s}, &resp)
	return outcome[M]{diags: resp.Diagnostics}
}

func newFlag(t *testing.T, ctx context.Context, data any) harness[flagModel] {
	return newHarness[flagModel](t, ctx, NewFlagResource(), data)
}

func newSegment(t *testing.T, ctx context.Context, data any) harness[segmentModel] {
	return newHarness[segmentModel](t, ctx, NewSegmentResource(), data)
}

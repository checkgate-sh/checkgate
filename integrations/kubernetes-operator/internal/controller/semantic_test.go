package controller

import (
	"encoding/json"
	"testing"

	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

func mustDesired(t *testing.T, desired, current *checkgate.Flag) desiredState {
	t.Helper()
	ds, err := newDesiredState(desired, current)
	if err != nil {
		t.Fatal(err)
	}
	return ds
}

func TestRequestMatchesUpdateSemantically(t *testing.T) {
	desired := &checkgate.Flag{
		Key: "f", IsEnabled: true, RolloutPercentage: ptrInt(50), FlagType: "string",
		DefaultValue: json.RawMessage(`{"b":1,"a":[1,2]}`),
		Rules:        []checkgate.TargetingRule{{Attribute: "plan", Operator: "equals", Values: []string{"pro"}}},
		Tags:         []string{"x"},
	}
	current := &checkgate.Flag{Key: "f", FlagType: "string", Description: ptrStr("old")}
	ds := mustDesired(t, desired, current)

	cases := []struct {
		name  string
		patch string
		want  bool
	}{
		{"same body, keys reordered, numbers respelled",
			`{"tags":["x"],"rules":[{"values":["pro"],"operator":"equals","attribute":"plan"}],
			  "default_value":{"a":[1.0,2],"b":1e0},"rollout_percentage":50.0,"is_enabled":true,
			  "description":null,"variants":[],"prerequisites":[],"disabled_value":null,"owner_email":null}`, true},
		{"explicit defaults vs omitted: description \"\" is null, no operator is equals",
			`{"tags":["x"],"rules":[{"attribute":"plan","values":["pro"],"segment_key":"","variant":null}],
			  "default_value":{"a":[1,2],"b":1},"rollout_percentage":50,"is_enabled":true,"description":""}`, true},
		{"partial patch leaves the old description",
			`{"tags":["x"],"rules":[{"attribute":"plan","operator":"equals","values":["pro"]}],
			  "default_value":{"a":[1,2],"b":1},"rollout_percentage":50,"is_enabled":true}`, false},
		{"different rollout",
			`{"tags":["x"],"rules":[{"attribute":"plan","operator":"equals","values":["pro"]}],
			  "default_value":{"a":[1,2],"b":1},"rollout_percentage":51,"is_enabled":true,"description":null}`, false},
		{"different nested value",
			`{"tags":["x"],"rules":[{"attribute":"plan","operator":"equals","values":["pro"]}],
			  "default_value":{"a":[2,1],"b":1},"rollout_percentage":50,"is_enabled":true,"description":null}`, false},
		{"different rule",
			`{"tags":["x"],"rules":[{"attribute":"plan","operator":"not_equals","values":["pro"]}],
			  "default_value":{"a":[1,2],"b":1},"rollout_percentage":50,"is_enabled":true,"description":null}`, false},
		{"tags order matters",
			`{"tags":["x","y"],"rules":[{"attribute":"plan","operator":"equals","values":["pro"]}],
			  "default_value":{"a":[1,2],"b":1},"rollout_percentage":50,"is_enabled":true,"description":null}`, false},
		{"not an object", `[1]`, false},
	}
	for _, c := range cases {
		cr := &checkgate.ChangeRequest{Action: checkgate.ChangeRequestUpdate, Patch: json.RawMessage(c.patch)}
		if got := requestMatches(ds, cr, current); got != c.want {
			t.Errorf("%s: requestMatches = %v, want %v", c.name, got, c.want)
		}
	}
	// An update request does not match while the flag is missing, nor a
	// create request while it exists.
	body := `{"tags":["x"],"rules":[{"attribute":"plan","operator":"equals","values":["pro"]}],
		"default_value":{"a":[1,2],"b":1},"rollout_percentage":50,"is_enabled":true,"description":null}`
	if requestMatches(ds, &checkgate.ChangeRequest{Action: checkgate.ChangeRequestUpdate, Patch: json.RawMessage(body)}, nil) {
		t.Error("update request matched a missing flag")
	}
	if requestMatches(ds, &checkgate.ChangeRequest{Action: checkgate.ChangeRequestCreate, Patch: json.RawMessage(body)}, current) {
		t.Error("create request matched an existing flag")
	}
}

func TestRequestMatchesCreateWithServerDefaults(t *testing.T) {
	desired := &checkgate.Flag{Key: "f", IsEnabled: true, DefaultValue: json.RawMessage("true")}
	ds := mustDesired(t, desired, nil)
	// What a 0.2.0 server stores for that POST: its own serialization.
	stored := `{"key":"f","tags":[],"rules":[],"flag_type":"boolean","is_enabled":true,
		"description":null,"owner_email":null,"default_value":true,"rollout_percentage":null}`
	if !requestMatches(ds, &checkgate.ChangeRequest{Action: checkgate.ChangeRequestCreate, Patch: json.RawMessage(stored)}, nil) {
		t.Error("server-normalized create request did not match")
	}
	other := `{"key":"f","is_enabled":true,"default_value":false}`
	if requestMatches(ds, &checkgate.ChangeRequest{Action: checkgate.ChangeRequestCreate, Patch: json.RawMessage(other)}, nil) {
		t.Error("different create request matched")
	}
}

func TestInSync(t *testing.T) {
	current := &checkgate.Flag{Key: "f", IsEnabled: true, FlagType: "boolean", Description: ptrStr(""), Tags: []string{}}
	if ok, _ := inSync(mustDesired(t, &checkgate.Flag{Key: "f", IsEnabled: true}, current), current); !ok {
		t.Error("equal flag (empty flag_type in spec, \"\" description) reported out of sync")
	}
	if ok, _ := inSync(mustDesired(t, &checkgate.Flag{Key: "f", IsEnabled: false}, current), current); ok {
		t.Error("is_enabled difference not detected")
	}
	// Fields the spec cannot set are still cleared by ReplaceFlag, so a
	// stored prerequisite is drift.
	withPrereq := *current
	withPrereq.Prerequisites = []checkgate.Prerequisite{{FlagKey: "other"}}
	if ok, _ := inSync(mustDesired(t, &checkgate.Flag{Key: "f", IsEnabled: true}, &withPrereq), &withPrereq); ok {
		t.Error("prerequisite drift not detected")
	}
	// A spec type differs from the stored one.
	if ok, _ := inSync(mustDesired(t, &checkgate.Flag{Key: "f", IsEnabled: true, FlagType: "string"}, current), current); ok {
		t.Error("flag_type difference not detected")
	}
}

func ptrStr(s string) *string { return &s }

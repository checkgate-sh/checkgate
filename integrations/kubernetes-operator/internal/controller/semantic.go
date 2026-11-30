package controller

import (
	"bytes"
	"encoding/json"
	"fmt"
	"math/big"
	"reflect"

	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

// The operator decides whether a flag is in sync, and whether a pending change
// request would produce the desired state, by comparing canonical forms of
// the fields it manages, never raw JSON. The canonical form:
//
//   - ignores object key order (the server stores patches as JSONB, which
//     reorders keys) and keys the operator does not manage;
//   - compares numbers by value (1, 1.0 and 1e0 are equal);
//   - treats an omitted field, null and the server's default as the same
//     value: no rules = [] , no flag_type = "boolean", no description = "" =
//     null, a rule without an operator = "equals", and so on (see
//     canonicalFlag).
//
// An update request is matched by its effect: its patch is merged onto the
// current flag the way the server merges it (top-level keys replace), and the
// result is compared. A create request's patch is the whole new flag.

// canonNum is a JSON number in canonical form, kept distinct from strings.
type canonNum string

// canonDoc is a flag's managed fields in canonical form.
type canonDoc map[string]any

// flagObject encodes a flag as a JSON object.
func flagObject(f *checkgate.Flag) (map[string]any, error) {
	b, err := json.Marshal(f)
	if err != nil {
		return nil, err
	}
	return decodeObject(b)
}

// decodeObject decodes raw JSON that must be an object, keeping numbers exact.
func decodeObject(raw []byte) (map[string]any, error) {
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	var v any
	if err := dec.Decode(&v); err != nil {
		return nil, err
	}
	m, ok := v.(map[string]any)
	if !ok {
		return nil, fmt.Errorf("expected a JSON object, got %T", v)
	}
	return m, nil
}

// mergePatch applies patch to base the way the server merges a PATCH body:
// each top-level key of patch replaces the stored value.
func mergePatch(base, patch map[string]any) map[string]any {
	out := make(map[string]any, len(base)+len(patch))
	for k, v := range base {
		out[k] = v
	}
	for k, v := range patch {
		out[k] = v
	}
	return out
}

// canonicalFlag reduces a flag object to the fields the operator manages, in
// canonical form.
func canonicalFlag(m map[string]any) canonDoc {
	return canonDoc{
		"is_enabled":         m["is_enabled"] == true,
		"rollout_percentage": canonValue(m["rollout_percentage"]),
		"description":        emptyAsNil(m["description"]),
		"flag_type":          stringOr(m["flag_type"], "boolean"),
		"default_value":      canonValue(m["default_value"]),
		"disabled_value":     canonValue(m["disabled_value"]),
		"rules":              canonList(m["rules"], canonRule),
		"variants":           canonList(m["variants"], canonVariant),
		"prerequisites":      canonList(m["prerequisites"], canonPrerequisite),
		"tags":               canonList(m["tags"], canonValue),
		"owner_email":        emptyAsNil(m["owner_email"]),
	}
}

func canonRule(v any) any {
	r, ok := v.(map[string]any)
	if !ok {
		return canonValue(v)
	}
	out := map[string]any{
		"attribute": stringOr(r["attribute"], ""),
		"operator":  stringOr(r["operator"], "equals"),
		"values":    canonList(r["values"], canonValue),
	}
	if s := emptyAsNil(r["segment_key"]); s != nil {
		out["segment_key"] = s
	}
	if r["variant"] != nil {
		out["variant"] = canonValue(r["variant"])
	}
	return out
}

func canonVariant(v any) any {
	w, ok := v.(map[string]any)
	if !ok {
		return canonValue(v)
	}
	return map[string]any{
		"weight": canonValue(w["weight"]),
		"value":  canonValue(w["value"]),
	}
}

func canonPrerequisite(v any) any {
	p, ok := v.(map[string]any)
	if !ok {
		return canonValue(v)
	}
	out := map[string]any{"flag_key": stringOr(p["flag_key"], "")}
	if p["required_value"] != nil {
		out["required_value"] = canonValue(p["required_value"])
	}
	return out
}

// canonList canonicalizes each element; a missing or null list is empty.
func canonList(v any, elem func(any) any) []any {
	items, _ := v.([]any)
	out := make([]any, 0, len(items))
	for _, it := range items {
		out = append(out, elem(it))
	}
	return out
}

// canonValue canonicalizes an arbitrary JSON value: numbers by value, objects
// and arrays recursively (maps already ignore key order).
func canonValue(v any) any {
	switch t := v.(type) {
	case json.Number:
		if r, ok := new(big.Rat).SetString(t.String()); ok {
			return canonNum(r.RatString())
		}
		return canonNum(t.String())
	case map[string]any:
		out := make(map[string]any, len(t))
		for k, e := range t {
			out[k] = canonValue(e)
		}
		return out
	case []any:
		out := make([]any, len(t))
		for i, e := range t {
			out[i] = canonValue(e)
		}
		return out
	default:
		return v
	}
}

func emptyAsNil(v any) any {
	if s, ok := v.(string); ok && s == "" {
		return nil
	}
	return canonValue(v)
}

func stringOr(v any, def string) any {
	if s, ok := v.(string); ok && s != "" {
		return s
	}
	if v == nil {
		return def
	}
	return canonValue(v)
}

// desiredState is the target the operator reconciles toward, in canonical
// form, for both shapes a write can take.
type desiredState struct {
	// update is the flag a ReplaceFlag of the spec would leave, given the
	// current flag (only flag_type is taken from it when the spec has none).
	update canonDoc
	// create is the flag a creation from the spec would produce.
	create canonDoc
}

// newDesiredState canonicalizes desired. current may be nil (flag missing).
func newDesiredState(desired, current *checkgate.Flag) (desiredState, error) {
	obj, err := flagObject(desired)
	if err != nil {
		return desiredState{}, err
	}
	ds := desiredState{create: canonicalFlag(obj)}
	if desired.FlagType == "" && current != nil && current.FlagType != "" {
		// ReplaceFlag leaves the stored type alone when the spec has none.
		obj["flag_type"] = current.FlagType
	}
	ds.update = canonicalFlag(obj)
	return ds, nil
}

// inSync reports whether the current flag already matches the desired state.
func inSync(ds desiredState, current *checkgate.Flag) (bool, error) {
	obj, err := flagObject(current)
	if err != nil {
		return false, err
	}
	return reflect.DeepEqual(canonicalFlag(obj), ds.update), nil
}

// requestMatches reports whether approving cr would produce the desired
// state. current is the flag as it is now (nil when it does not exist): an
// update request is judged by its effect on it; a create request only
// matches while the flag does not exist, and an update only while it does.
func requestMatches(ds desiredState, cr *checkgate.ChangeRequest, current *checkgate.Flag) bool {
	patch, err := decodeObject(cr.Patch)
	if err != nil {
		return false
	}
	switch {
	case current == nil && cr.Action == checkgate.ChangeRequestCreate:
		return reflect.DeepEqual(canonicalFlag(patch), ds.create)
	case current != nil && cr.Action == checkgate.ChangeRequestUpdate:
		base, err := flagObject(current)
		if err != nil {
			return false
		}
		return reflect.DeepEqual(canonicalFlag(mergePatch(base, patch)), ds.update)
	default:
		return false
	}
}

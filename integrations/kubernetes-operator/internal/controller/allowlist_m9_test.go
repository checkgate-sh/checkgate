package controller

import (
	"strings"
	"testing"
)

// v0.3.0 M9: the server allow-list is required unless the operator starts
// with the explicit --allow-any-server-url opt-out.
func TestResolveAllowedServersRequiresAListOrTheOptOut(t *testing.T) {
	// Neither: refused, and the message names both ways out.
	for _, list := range []string{"", " , ,"} {
		_, err := ResolveAllowedServers(list, false)
		if err == nil {
			t.Fatalf("%q without the opt-out: want an error", list)
		}
		for _, want := range []string{"--allowed-server-urls", "--allow-any-server-url"} {
			if !strings.Contains(err.Error(), want) {
				t.Errorf("error %q does not mention %s", err, want)
			}
		}
	}

	// The opt-out alone: any server (empty list).
	got, err := ResolveAllowedServers("", true)
	if err != nil || len(got) != 0 {
		t.Fatalf("opt-out: got %v, %v; want an empty list", got, err)
	}

	// A list alone: parsed as before.
	got, err = ResolveAllowedServers("https://Flags.Example.com:443", false)
	if err != nil || len(got) != 1 || got[0] != "https://flags.example.com" {
		t.Fatalf("list: got %v, %v", got, err)
	}

	// Both: refused, so the opt-out cannot silently widen a list.
	if _, err := ResolveAllowedServers("https://flags.example.com", true); err == nil {
		t.Fatal("list and opt-out together: want an error")
	}

	// A malformed list is still refused, opt-out or not.
	for _, allowAny := range []bool{false, true} {
		if _, err := ResolveAllowedServers("flags.example.com", allowAny); err == nil {
			t.Errorf("malformed list (allowAny=%v): want an error", allowAny)
		}
	}
}

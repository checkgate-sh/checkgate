package checkgate

import (
	"context"
	"errors"
	"net/http"
	"strings"
	"testing"
	"time"
)

// A successful response larger than MaxResponseBytes is refused, not read
// into memory.
func TestOversizedResponseIsRefused(t *testing.T) {
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Write([]byte(`{"key":"f","description":"`))
		w.Write([]byte(strings.Repeat("x", MaxResponseBytes)))
		w.Write([]byte(`"}`))
	})
	_, err := c.GetFlag(context.Background(), "env1", "f")
	if !errors.Is(err, ErrResponseTooLarge) {
		t.Fatalf("want ErrResponseTooLarge, got %v", err)
	}
}

// A response just under the cap still decodes.
func TestResponseUnderTheCapDecodes(t *testing.T) {
	desc := strings.Repeat("x", MaxResponseBytes-64)
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte(`{"key":"f","description":"` + desc + `"}`))
	})
	f, err := c.GetFlag(context.Background(), "env1", "f")
	if err != nil {
		t.Fatalf("GetFlag: %v", err)
	}
	if f.Description == nil || len(*f.Description) != len(desc) {
		t.Fatal("description not decoded")
	}
}

// Redirects are not followed, so the token is never sent to the redirect
// target, and the 3xx is reported as an APIError.
func TestRedirectsAreNotFollowed(t *testing.T) {
	var targetHits int
	_, target := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		targetHits++
		w.Write([]byte(`{"key":"f"}`))
	})
	for _, code := range []int{http.StatusFound, http.StatusTemporaryRedirect, http.StatusPermanentRedirect} {
		c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
			http.Redirect(w, r, target.URL+r.URL.Path, code)
		})
		_, err := c.ReplaceFlag(context.Background(), "env1", "f", &Flag{Key: "f"})
		var apiErr *APIError
		if !errors.As(err, &apiErr) || apiErr.StatusCode != code {
			t.Fatalf("%d: want APIError with status %d, got %v", code, code, err)
		}
	}
	if targetHits != 0 {
		t.Fatalf("redirect target received %d requests", targetHits)
	}
}

// A caller-supplied HTTP client is used (its timeout applies) without
// following redirects, and is not itself modified.
func TestWithHTTPClientDoesNotFollowRedirects(t *testing.T) {
	hc := &http.Client{Timeout: 5 * time.Second}
	_, target := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		t.Error("redirect followed")
	})
	_, srv := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, target.URL, http.StatusFound)
	})
	c, err := NewClient(srv.URL, "tok", WithHTTPClient(hc))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.GetFlag(context.Background(), "env1", "f"); err == nil {
		t.Fatal("want an error for a redirect")
	}
	if hc.CheckRedirect != nil {
		t.Fatal("the caller's http.Client was modified")
	}
	if c.httpClient.Timeout != 5*time.Second {
		t.Fatalf("caller's timeout not kept: %v", c.httpClient.Timeout)
	}
}

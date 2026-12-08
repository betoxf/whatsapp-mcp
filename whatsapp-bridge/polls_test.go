package main

import (
	"strings"
	"testing"
)

func TestPollLabels(t *testing.T) {
	labels, err := pollLabels("Lunch?", []string{" Tacos ", "Pizza"}, nil)
	if err != nil || strings.Join(labels, "|") != "Tacos|Pizza" {
		t.Fatalf("plain poll: %v %v", labels, err)
	}
	// With pictures the options are numbered so each caption names its option
	labels, err = pollLabels("Which truck?", []string{"Red", "Blue", "None"}, []string{"/a/red.jpg", "/a/blue.PNG", ""})
	if err != nil || strings.Join(labels, "|") != "1. Red|2. Blue|3. None" {
		t.Fatalf("numbered poll: %v %v", labels, err)
	}
	for name, c := range map[string]struct {
		q       string
		options []string
		images  []string
	}{
		"no question":        {" ", []string{"a", "b"}, nil},
		"one option":         {"q", []string{"a"}, nil},
		"too many":           {"q", strings.Split("a b c d e f g h i j k l m", " "), nil},
		"empty option":       {"q", []string{"a", " "}, nil},
		"same option":        {"q", []string{"Yes", "yes"}, nil},
		"same with pictures": {"q", []string{"Yes", "yes "}, []string{"/a.jpg", "/b.jpg"}},
		"pictures mismatch":  {"q", []string{"a", "b"}, []string{"/x.jpg"}},
		"not a picture":      {"q", []string{"a", "b"}, []string{"/x.pdf", ""}},
	} {
		if _, err := pollLabels(c.q, c.options, c.images); err == nil {
			t.Errorf("%s: expected an error", name)
		}
	}
}

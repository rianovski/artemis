// Package integrationheader names the header machine callers (such as the
// alert webhook) put the shared integration secret in.
package integrationheader

import "net/http"

// Name is the header the secret travels in.
const Name = "X-Artemis-Integration-Secret"

// Get returns the secret a request presents.
func Get(header http.Header) string {
	return header.Get(Name)
}

// Set puts secret in the header.
func Set(header http.Header, secret string) {
	header.Set(Name, secret)
}

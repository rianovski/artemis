package artemis

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// hostLinkTTL is long enough for a host to start its download; the host asks
// again, and gets a new link, when it did not.
const hostLinkTTL = 15 * time.Minute

// HostPackageLinks makes and checks links with which an enrolled host
// downloads its update through Artemis Insight, for a registry only Artemis
// Insight can read. A link names one release and one OS and expires. It is
// signed with a key made from the registry login, so every replica agrees on
// it and a new login ends the old links.
type HostPackageLinks struct {
	base string
	key  []byte
}

// NewHostPackageLinks is nil without a login or an https address to link to.
func NewHostPackageLinks(publicURL, path string, login RegistryLogin) *HostPackageLinks {
	base := strings.TrimRight(strings.TrimSpace(publicURL), "/")
	if !login.set() || !strings.HasPrefix(base, "https://") {
		return nil
	}
	mac := hmac.New(sha256.New, []byte(login.Password))
	mac.Write([]byte("artemis host package links v1"))
	return &HostPackageLinks{base: base + path, key: mac.Sum(nil)}
}

func (l *HostPackageLinks) sign(version, osName, expires string) string {
	mac := hmac.New(sha256.New, l.key)
	mac.Write([]byte(version + "\n" + osName + "\n" + expires))
	return base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
}

// Link is where a host downloads version for osName.
func (l *HostPackageLinks) Link(version, osName string) string {
	expires := strconv.FormatInt(time.Now().Add(hostLinkTTL).Unix(), 10)
	return l.base + "?" + url.Values{"os": {osName}, "version": {version}, "expires": {expires},
		"signature": {l.sign(version, osName, expires)}}.Encode()
}

// Valid reports whether a request's query is one of these links, still good.
func (l *HostPackageLinks) Valid(query url.Values) bool {
	if l == nil {
		return false
	}
	expires := query.Get("expires")
	until, err := strconv.ParseInt(expires, 10, 64)
	if err != nil || time.Now().Unix() > until {
		return false
	}
	want := l.sign(query.Get("version"), query.Get("os"), expires)
	return hmac.Equal([]byte(want), []byte(query.Get("signature")))
}

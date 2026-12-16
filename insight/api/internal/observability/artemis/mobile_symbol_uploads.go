package artemis

import (
	"archive/zip"
	"bufio"
	"compress/gzip"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Uploaded debug files. The SDK's build tooling (the Android Gradle plugin
// after R8, the iOS package's build-phase script after linking) sends a
// build's R8 mapping or dSYMs to core-api with the app's key, as Sentry's do,
// so no pipeline step publishes them and no git project is configured. They
// are kept on core-api's volume in the same form the git fetch leaves in its
// cache (a gzipped mapping.txt; a directory of DWARF files with an index), and
// are read before the git artifact, which stays the fallback.
//
//	<uploads>/<sha256(app)>/<build>/mapping.txt.gz
//	<uploads>/<sha256(app)>/<build>/dsym/{index,<n>}
//	<uploads>/<sha256(app)>/_uuid/<UUID>       the build that holds that image's dSYM
//
// dSYMs are also found by the UUIDs a crash stack's "Binary Images:" names
// (iOS SDK 0.3.1+), so an app that sends no build id is still symbolicated:
// the build phase then uploads under the main binary's UUID.
const (
	SymbolUploadMaxBytes     = 512 << 20 // one upload as sent (gzip or zip)
	symbolMappingMaxBytes    = 2 << 30   // a mapping.txt once unpacked
	symbolUploadsKeepPerApp  = 200
	symbolUploadsKeepFor     = 180 * 24 * time.Hour
	symbolMappingProbeLines  = 200
	symbolUploadBuildMaxSize = 64
)

// A build id is the pipeline's (digits) or one the tooling made (a UUID).
var symbolBuildPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)

var (
	ErrSymbolBuild   = errors.New("artemis: build id must be 1-64 letters, digits, '.', '_' or '-'")
	ErrSymbolContent = errors.New("artemis: the upload holds no R8 mapping or dSYM")
)

// ValidSymbolBuild says whether build can name an uploaded build.
func ValidSymbolBuild(build string) bool {
	return symbolBuildPattern.MatchString(build) && !strings.Contains(build, "..")
}

// WithUploads reads (and keeps) uploaded debug files under dir; "" turns it off.
func (m *TFSMappings) WithUploads(dir string) *TFSMappings {
	m.uploads = dir
	return m
}

// Uploads says whether uploaded debug files are accepted.
func (m *TFSMappings) Uploads() bool { return m != nil && m.uploads != "" }

func (m *TFSMappings) uploadDir(app, build string) string {
	return filepath.Join(m.uploads, fmt.Sprintf("%x", sha256.Sum256([]byte(app))), build)
}

// uploaded is the path of an uploaded file, or "" when there is none.
func (m *TFSMappings) uploaded(app, build, name string) string {
	if m.uploads == "" || !ValidSymbolBuild(build) {
		return ""
	}
	p := filepath.Join(m.uploadDir(app, build), name)
	if _, err := os.Stat(p); err != nil {
		return ""
	}
	return p
}

// StoreMapping keeps a build's R8 mapping, sent as mapping.txt or gzipped.
// A second upload for the same build replaces the first.
func (m *TFSMappings) StoreMapping(app, build string, body io.Reader) error {
	if !ValidSymbolBuild(build) {
		return ErrSymbolBuild
	}
	in := bufio.NewReader(body)
	if magic, _ := in.Peek(2); len(magic) == 2 && magic[0] == 0x1f && magic[1] == 0x8b {
		gz, err := gzip.NewReader(in)
		if err != nil {
			return ErrSymbolContent
		}
		defer gz.Close()
		in = bufio.NewReader(gz)
	}
	if !looksLikeMapping(in) {
		return ErrSymbolContent
	}
	dir := m.uploadDir(app, build)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	out, err := os.CreateTemp(dir, "partial-*")
	if err != nil {
		return err
	}
	gz := gzip.NewWriter(out)
	n, copyErr := io.Copy(gz, io.LimitReader(in, symbolMappingMaxBytes+1))
	closeErr := gz.Close()
	out.Close()
	if copyErr == nil && n > symbolMappingMaxBytes {
		copyErr = errors.New("artemis: mapping too large")
	}
	if copyErr != nil || closeErr != nil {
		os.Remove(out.Name())
		return errors.Join(copyErr, closeErr)
	}
	if err := os.Rename(out.Name(), filepath.Join(dir, "mapping.txt.gz")); err != nil {
		os.Remove(out.Name())
		return err
	}
	m.prune(app)
	return nil
}

// looksLikeMapping peeks at the first lines: R8 writes "# comments" and then
// "original.Class -> obfuscated:" lines.
func looksLikeMapping(in *bufio.Reader) bool {
	head, _ := in.Peek(64 << 10)
	lines := strings.Split(string(head), "\n")
	for i, line := range lines {
		if i >= symbolMappingProbeLines {
			break
		}
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		return strings.Contains(line, " -> ") && strings.HasSuffix(line, ":")
	}
	return false
}

// StoreDsyms keeps the DWARF files of a zip of one build's dSYM bundles.
// A second upload for the same build replaces the first.
func (m *TFSMappings) StoreDsyms(app, build string, zr *zip.Reader) error {
	if !ValidSymbolBuild(build) {
		return ErrSymbolBuild
	}
	found := false
	for _, f := range zr.File {
		if isDwarfMember(f.Name) {
			found = true
			break
		}
	}
	if !found {
		return ErrSymbolContent
	}
	dir := m.uploadDir(app, build)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	target := filepath.Join(dir, "dsym")
	// Unpacked beside the old copy, which is moved aside only once the new
	// one is whole, so a reader never sees a half-written index.
	next := target + ".next"
	os.RemoveAll(next)
	if err := unpackDsyms(zr, dir, next); err != nil {
		os.RemoveAll(next)
		return err
	}
	old := target + ".old"
	os.RemoveAll(old)
	if _, err := os.Stat(target); err == nil {
		dsymLock.Lock()
		err = os.Rename(target, old)
		dsymLock.Unlock()
		if err != nil {
			os.RemoveAll(next)
			return err
		}
	}
	if err := os.Rename(next, target); err != nil {
		return err
	}
	os.RemoveAll(old)
	if index, err := readDsymIndex(target); err == nil {
		uuids := filepath.Join(filepath.Dir(dir), symbolUUIDDir)
		if err := os.MkdirAll(uuids, 0o700); err == nil {
			for uuid := range index.files {
				if dsymUUIDPattern.MatchString(uuid) {
					_ = os.WriteFile(filepath.Join(uuids, uuid), []byte(build), 0o600)
				}
			}
		}
	}
	m.prune(app)
	return nil
}

// symbolUUIDDir cannot be a build: a build starts with a letter or digit.
const symbolUUIDDir = "_uuid"

var dsymUUIDPattern = regexp.MustCompile(`^[0-9A-F]{32}$`)

// DsymDirForImages is the uploaded dSYM directory holding one of the given
// image UUIDs, or "".
func (m *TFSMappings) DsymDirForImages(app string, uuids []string) string {
	if m.uploads == "" {
		return ""
	}
	root := filepath.Dir(m.uploadDir(app, "x"))
	for _, uuid := range uuids {
		uuid = strings.ToUpper(uuid)
		if !dsymUUIDPattern.MatchString(uuid) {
			continue
		}
		build, err := os.ReadFile(filepath.Join(root, symbolUUIDDir, uuid))
		if err != nil {
			continue
		}
		if p := m.uploaded(app, strings.TrimSpace(string(build)), "dsym"); p != "" {
			return p
		}
	}
	return ""
}

// prune keeps an app's newest symbolUploadsKeepPerApp builds and none older
// than symbolUploadsKeepFor.
func (m *TFSMappings) prune(app string) {
	root := filepath.Dir(m.uploadDir(app, "x"))
	entries, err := os.ReadDir(root)
	if err != nil {
		return
	}
	type build struct {
		name string
		at   time.Time
	}
	var builds []build
	for _, e := range entries {
		if !e.IsDir() || e.Name() == symbolUUIDDir {
			continue
		}
		info, err := e.Info()
		if err != nil {
			continue
		}
		builds = append(builds, build{e.Name(), info.ModTime()})
	}
	sort.Slice(builds, func(i, j int) bool { return builds[i].at.After(builds[j].at) })
	cutoff := time.Now().Add(-symbolUploadsKeepFor)
	for i, b := range builds {
		if i >= symbolUploadsKeepPerApp || b.at.Before(cutoff) {
			dsymLock.Lock()
			os.RemoveAll(filepath.Join(root, b.name))
			dsymLock.Unlock()
		}
	}
	// A UUID whose build is gone points nowhere.
	uuids, _ := os.ReadDir(filepath.Join(root, symbolUUIDDir))
	for _, u := range uuids {
		build, err := os.ReadFile(filepath.Join(root, symbolUUIDDir, u.Name()))
		if err != nil {
			continue
		}
		if _, err := os.Stat(filepath.Join(root, strings.TrimSpace(string(build)))); err != nil {
			os.Remove(filepath.Join(root, symbolUUIDDir, u.Name()))
		}
	}
}

package artemis

import (
	"archive/zip"
	"bufio"
	"context"
	"debug/dwarf"
	"debug/macho"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
)

// iOS release builds carry no symbol names, so a crash's frames are addresses
// ("3 Orders 0x0000000104a2c2a4 Orders + 74404"). The SDK (0.3.1) ends every
// crash stack with the app's "Binary Images:" (load address, name, UUID); the
// app's pipeline publishes its dSYMs as build artifact "artemis-dsym" and sends
// the build id as app.build, as Android does with R8. This file fetches those
// dSYMs, keeps each DWARF file on local disk named in an index by UUID, and
// maps every frame of a listed image to function, file and line with
// debug/dwarf. A frame of an image without a matching dSYM is left as it is.
const (
	dsymArtifactName = "artemis-dsym"
	dsymMaxFiles     = 64
	dsymMaxBytes     = 1 << 30
)

var (
	dsymImageLine = regexp.MustCompile(`^0x([0-9a-fA-F]{1,16}) (\S+) <([0-9A-Fa-f]{32})>$`)
	dsymFrameLine = regexp.MustCompile(`^(\s*\d+\s+)(\S+)(\s+)0x([0-9a-fA-F]{1,16})\b(.*)$`)
)

// MobileSymbols gives the dSYMs of one build of an app: a directory whose
// "index" names one DWARF file per UUID, or ErrMappingPending while fetching.
type MobileSymbols interface {
	DsymDir(ctx context.Context, app, build string) (string, error)
}

func (m *TFSMappings) DsymDir(ctx context.Context, app, build string) (string, error) {
	if p := m.uploaded(app, build, "dsym"); p != "" {
		return p, nil
	}
	return m.ensure(ctx, app, build, "dsym", func(key string) string {
		return filepath.Join(m.dir, "dsym-"+key)
	}, m.downloadDsym)
}

// downloadDsym unpacks every DWARF file under a .dSYM bundle of the artifact
// (dSYMs/<App>.app.dSYM/Contents/Resources/DWARF/<App>) and indexes it by the
// UUID of each architecture it holds. The directory appears only when whole.
func (m *TFSMappings) downloadDsym(ctx context.Context, project, build, target string) error {
	return m.downloadArtifact(ctx, project, build, dsymArtifactName, func(zr *zip.Reader) error {
		return unpackDsyms(zr, m.dir, target)
	})
}

// unpackDsyms writes zr's DWARF files and their index to target (via a
// temporary directory in dir, so target only ever appears whole).
func unpackDsyms(zr *zip.Reader, dir, target string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	tmp, err := os.MkdirTemp(dir, "partial-dsym-*")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	var index strings.Builder
	files, total := 0, int64(0)
	for _, f := range zr.File {
		if !isDwarfMember(f.Name) || files >= dsymMaxFiles {
			continue
		}
		if total += int64(f.UncompressedSize64); total > dsymMaxBytes {
			return errors.New("artemis: dSYMs too large")
		}
		name := fmt.Sprintf("%d.dwarf", files)
		if err := unzipTo(f, filepath.Join(tmp, name)); err != nil {
			return err
		}
		slices, err := machoSlices(filepath.Join(tmp, name))
		image := path.Base(strings.ReplaceAll(f.Name, "\\", "/"))
		if err != nil || strings.ContainsAny(image, " \n") {
			os.Remove(filepath.Join(tmp, name))
			continue
		}
		for _, sl := range slices {
			fmt.Fprintf(&index, "%s %s %s %s\n", sl.uuid, name, image, sl.arch)
		}
		files++
	}
	if index.Len() == 0 {
		return ErrSymbolContent
	}
	if err := os.WriteFile(filepath.Join(tmp, "index"), []byte(index.String()), 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, target)
}

// isDwarfMember is a file directly in a dSYM bundle's Contents/Resources/DWARF.
func isDwarfMember(name string) bool {
	name = strings.ReplaceAll(name, "\\", "/")
	dir, file := path.Split(name)
	return file != "" && !strings.Contains(name, "..") &&
		strings.HasSuffix(dir, "/Contents/Resources/DWARF/") && strings.Contains(dir, ".dSYM/")
}

func unzipTo(f *zip.File, to string) error {
	in, err := f.Open()
	if err != nil {
		return err
	}
	defer in.Close()
	out, err := os.OpenFile(to, os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	_, copyErr := io.Copy(out, io.LimitReader(in, dsymMaxBytes))
	return errors.Join(copyErr, out.Close())
}

// machoSlice is one architecture of a Mach-O: its UUID and CPU.
type machoSlice struct{ uuid, arch string }

// machoSlices is every architecture in a Mach-O (thin or fat).
func machoSlices(file string) ([]machoSlice, error) {
	if fat, err := macho.OpenFat(file); err == nil {
		defer fat.Close()
		var out []machoSlice
		for _, a := range fat.Arches {
			if u := uuidOf(a.File); u != "" {
				out = append(out, machoSlice{u, archOf(a.Cpu)})
			}
		}
		return out, nil
	}
	f, err := macho.Open(file)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	if u := uuidOf(f); u != "" {
		return []machoSlice{{u, archOf(f.Cpu)}}, nil
	}
	return nil, errors.New("artemis: no LC_UUID")
}

func archOf(c macho.Cpu) string {
	switch c {
	case macho.CpuArm64:
		return "arm64"
	case macho.CpuAmd64:
		return "x86_64"
	}
	return "other"
}

const lcUUID = 0x1b

func uuidOf(f *macho.File) string {
	for _, l := range f.Loads {
		raw := l.Raw()
		if len(raw) >= 24 && f.ByteOrder.Uint32(raw) == lcUUID {
			return strings.ToUpper(hex.EncodeToString(raw[8:24]))
		}
	}
	return ""
}

// dsymImage is one line of a stack's "Binary Images:" section.
type dsymImage struct {
	load uint64
	uuid string
}

// splitImages parses and removes a stack's "Binary Images:" section.
func splitImages(stack string) (string, map[string]dsymImage) {
	frames, section, ok := strings.Cut(stack, "Binary Images:\n")
	if !ok {
		return stack, nil
	}
	images := map[string]dsymImage{}
	for _, line := range strings.Split(section, "\n") {
		m := dsymImageLine.FindStringSubmatch(strings.TrimSpace(line))
		if m == nil {
			continue
		}
		load, err := strconv.ParseUint(m[1], 16, 64)
		if err == nil {
			images[m[2]] = dsymImage{load: load, uuid: strings.ToUpper(m[3])}
		}
	}
	return strings.TrimRight(frames, "\n"), images
}

// hasBinaryImages is a stack an iOS SDK wrote, symbolicated with dSYMs:
// with its Binary Images section (0.3.1), or with frames of a stripped build
// that name their offset in the image ("Orders 0x… Orders + 1192").
func hasBinaryImages(stack string) bool {
	if strings.Contains(stack, "\nBinary Images:\n") || strings.HasPrefix(stack, "Binary Images:\n") {
		return true
	}
	for _, line := range strings.Split(stack, "\n") {
		if m := dsymFrameLine.FindStringSubmatch(line); m != nil {
			if _, ok := imageOffset(m[2], m[5]); ok {
				return true
			}
		}
	}
	return false
}

// symbolOffset reads " symbol + 64", the tail of a frame with a symbol.
func symbolOffset(rest string) (string, uint64, bool) {
	name, off, ok := strings.Cut(strings.TrimSpace(rest), " + ")
	if !ok || name == "" || strings.ContainsAny(name, " ") {
		return "", 0, false
	}
	n, err := strconv.ParseUint(off, 10, 64)
	return name, n, err == nil
}

// imageOffset reads " Image + 1192", the tail of a frame with no symbol.
func imageOffset(image, rest string) (uint64, bool) {
	name, off, ok := strings.Cut(strings.TrimSpace(rest), " + ")
	if !ok || name != image {
		return 0, false
	}
	n, err := strconv.ParseUint(off, 10, 64)
	return n, err == nil
}

// symbolicate names every frame of a listed image found in dir's dSYMs. It
// reports false when no frame could be named (wrong or missing dSYMs).
func symbolicate(stack, dir string) (string, bool) {
	frames, images := splitImages(stack)
	index, err := readDsymIndex(dir)
	if err != nil {
		return stack, false
	}
	open := map[string]*dwarfFile{}
	defer func() {
		for _, d := range open {
			d.close()
		}
	}()
	named := false
	lines := strings.Split(frames, "\n")
	for i, line := range lines {
		m := dsymFrameLine.FindStringSubmatch(line)
		if m == nil {
			continue
		}
		addr, err := strconv.ParseUint(m[4], 16, 64)
		if err != nil {
			continue
		}
		// Where the frame lies in its image: from the Binary Images section
		// (SDK 0.3.1), else from "Image + offset", which a stripped release
		// build's frames carry (any SDK).
		uuid, offset, symbol, symOff := "", uint64(0), "", uint64(0)
		if img, ok := images[m[2]]; ok && addr >= img.load {
			uuid, offset = img.uuid, addr-img.load
		} else if off, ok := imageOffset(m[2], m[5]); ok {
			uuid, offset = index.images[m[2]], off
		} else if sym, off, ok := symbolOffset(m[5]); ok {
			// "main + 182344": the nearest symbol a stripped binary still
			// exports, placed by the dSYM's symbol table.
			uuid, symbol, symOff = index.images[m[2]], sym, off
		}
		file := index.files[uuid]
		if file == "" {
			continue
		}
		d := open[uuid]
		if d == nil {
			if d, err = openDwarf(filepath.Join(dir, file), uuid); err != nil {
				index.files[uuid] = ""
				continue
			}
			open[uuid] = d
		}
		pc := d.text + offset
		if symbol != "" {
			at, ok := d.symbol(symbol)
			if !ok {
				continue
			}
			pc = at + symOff
		}
		if i > 0 && pc > 0 {
			// A return address points after the call; look the call itself up.
			pc--
		}
		frames := d.lookup(pc)
		if len(frames) == 0 {
			continue
		}
		// Like Apple's crash reports: one line per inlined function, same
		// number and address, innermost first.
		out := make([]string, 0, len(frames))
		for k, f := range frames {
			text := frameText(f)
			if text == "" {
				continue
			}
			if k < len(frames)-1 {
				text += " [inlined]"
			}
			out = append(out, m[1]+m[2]+m[3]+"0x"+m[4]+" "+text)
		}
		if len(out) == 0 {
			continue
		}
		lines[i] = strings.Join(out, "\n")
		named = true
	}
	if !named {
		// Keep the images, so the stack can still be symbolicated by hand.
		return stack, false
	}
	return strings.Join(lines, "\n"), true
}

// dsymIndex is a build's dSYMs: the DWARF file of each UUID, and the UUID
// of each image name (arm64 first: what devices run).
type dsymIndex struct {
	files  map[string]string
	images map[string]string
}

func readDsymIndex(dir string) (dsymIndex, error) {
	out := dsymIndex{files: map[string]string{}, images: map[string]string{}}
	f, err := os.Open(filepath.Join(dir, "index"))
	if err != nil {
		return out, err
	}
	defer f.Close()
	arches := map[string]string{}
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		parts := strings.Fields(sc.Text())
		if len(parts) < 2 || filepath.Base(parts[1]) != parts[1] {
			continue
		}
		out.files[parts[0]] = parts[1]
		if len(parts) == 4 && (out.images[parts[2]] == "" || parts[3] == "arm64" && arches[parts[2]] != "arm64") {
			out.images[parts[2]] = parts[0]
			arches[parts[2]] = parts[3]
		}
	}
	return out, sc.Err()
}

// dwarfFile is one architecture of a dSYM, opened for lookups.
type dwarfFile struct {
	closer io.Closer
	data   *dwarf.Data
	text   uint64 // __TEXT's address in the file
	symtab *macho.Symtab
	syms   map[string]uint64
}

// symbol is the file address of a symbol as backtrace prints it (no leading
// underscore), from the dSYM's symbol table.
func (d *dwarfFile) symbol(name string) (uint64, bool) {
	if d.syms == nil {
		d.syms = map[string]uint64{}
		if d.symtab != nil {
			for _, sym := range d.symtab.Syms {
				if sym.Value != 0 {
					d.syms[strings.TrimPrefix(sym.Name, "_")] = sym.Value
				}
			}
		}
	}
	v, ok := d.syms[name]
	return v, ok
}

func (d *dwarfFile) close() { d.closer.Close() }

// openDwarf opens the architecture of file whose UUID is uuid.
func openDwarf(file, uuid string) (*dwarfFile, error) {
	pick := func(f *macho.File, c io.Closer) (*dwarfFile, error) {
		seg := f.Segment("__TEXT")
		if seg == nil {
			return nil, errors.New("artemis: dSYM has no __TEXT")
		}
		data, err := f.DWARF()
		if err != nil {
			return nil, err
		}
		return &dwarfFile{closer: c, data: data, text: seg.Addr, symtab: f.Symtab}, nil
	}
	if fat, err := macho.OpenFat(file); err == nil {
		for _, a := range fat.Arches {
			if uuidOf(a.File) == uuid {
				d, err := pick(a.File, fat)
				if err != nil {
					fat.Close()
				}
				return d, err
			}
		}
		fat.Close()
		return nil, errors.New("artemis: no architecture with that UUID")
	}
	f, err := macho.Open(file)
	if err != nil {
		return nil, err
	}
	if uuidOf(f) != uuid {
		f.Close()
		return nil, errors.New("artemis: UUID differs")
	}
	d, err := pick(f, f)
	if err != nil {
		f.Close()
	}
	return d, err
}

// dwarfFrame is one function of an address's inline chain.
type dwarfFrame struct {
	fn   string
	file string
	line int
}

// lookup names a file address: the function it is in and every function
// inlined there, innermost first, each with its source line (the innermost
// from the line table, each outer one where it called the inlined one).
func (d *dwarfFile) lookup(pc uint64) []dwarfFrame {
	r := d.data.Reader()
	cu, err := r.SeekPC(pc)
	if err != nil || cu == nil {
		return nil
	}
	file, line := "", 0
	var files []*dwarf.LineFile
	if lr, err := d.data.LineReader(cu); err == nil && lr != nil {
		files = lr.Files()
		var le dwarf.LineEntry
		if lr.SeekPC(pc, &le) == nil && le.File != nil {
			file, line = le.File.Name, le.Line
		}
	}
	// Entries come depth first, so the ones whose ranges hold pc come
	// outermost first: the subprogram, then each inlined call inside it.
	var chain []*dwarf.Entry
	for {
		e, err := r.Next()
		if err != nil || e == nil || e.Tag == dwarf.TagCompileUnit {
			break
		}
		if e.Tag != dwarf.TagSubprogram && e.Tag != dwarf.TagInlinedSubroutine {
			continue
		}
		if e.Tag == dwarf.TagSubprogram && len(chain) > 0 {
			break
		}
		ranges, err := d.data.Ranges(e)
		if err != nil {
			continue
		}
		for _, rg := range ranges {
			if pc >= rg[0] && pc < rg[1] {
				chain = append(chain, e)
				break
			}
		}
	}
	if len(chain) == 0 {
		if file == "" {
			return nil
		}
		return []dwarfFrame{{file: file, line: line}}
	}
	out := make([]dwarfFrame, 0, len(chain))
	for i := len(chain) - 1; i >= 0; i-- {
		out = append(out, dwarfFrame{fn: d.nameOf(chain[i], 0), file: file, line: line})
		// Where this inlined function was called is its caller's line.
		file, line = "", 0
		if idx, ok := chain[i].Val(dwarf.AttrCallFile).(int64); ok && idx >= 0 && int(idx) < len(files) && files[idx] != nil {
			file = files[idx].Name
		}
		if l, ok := chain[i].Val(dwarf.AttrCallLine).(int64); ok {
			line = int(l)
		}
	}
	return out
}

// frameText is a symbolicated frame's "function (file:line)".
func frameText(f dwarfFrame) string {
	if f.file == "" || strings.HasPrefix(path.Base(f.file), "<") {
		return f.fn
	}
	return strings.TrimSpace(fmt.Sprintf("%s (%s%s)", f.fn, path.Base(f.file), lineSuffix(f.line)))
}

// nameOf is an entry's name, following abstract_origin and specification.
func (d *dwarfFile) nameOf(e *dwarf.Entry, depth int) string {
	if name, ok := e.Val(dwarf.AttrName).(string); ok && name != "" {
		return name
	}
	if depth > 4 {
		return ""
	}
	for _, attr := range []dwarf.Attr{dwarf.AttrAbstractOrigin, dwarf.AttrSpecification} {
		if off, ok := e.Val(attr).(dwarf.Offset); ok {
			r := d.data.Reader()
			r.Seek(off)
			if next, err := r.Next(); err == nil && next != nil {
				return d.nameOf(next, depth+1)
			}
		}
	}
	return ""
}

// dsymLock keeps one symbolication at a time: a dSYM's DWARF is read into
// memory and can be large.
var dsymLock sync.Mutex

// appleStack is a stack in Apple's frame layout ("3 Orders 0x… symbol + 64").
func appleStack(stack string) bool {
	for _, line := range strings.SplitN(stack, "\n", 8) {
		if dsymFrameLine.MatchString(line) {
			return true
		}
	}
	return false
}

// symbolicateBuild is retrace for an iOS stack. A stack whose frames are all
// named already (a debug build) says nothing when no dSYM is found; one with
// addresses only says it is pending or missing.
func (s *Service) symbolicateBuild(ctx context.Context, app, build, stack string) (string, string) {
	unnamed := hasBinaryImages(stack)
	quiet := func(state string) string {
		if unnamed {
			return state
		}
		return ""
	}
	syms, ok := s.r8.(MobileSymbols)
	if !ok {
		return stack, ""
	}
	// An uploaded dSYM holding one of the stack's image UUIDs is an exact
	// match, so it is read before any build's dSYMs.
	dir, err := "", ErrNoMapping
	if byImage, ok := s.r8.(interface {
		DsymDirForImages(app string, uuids []string) string
	}); ok {
		_, images := splitImages(stack)
		var uuids []string
		for _, image := range images {
			uuids = append(uuids, image.uuid)
		}
		sort.Strings(uuids)
		if found := byImage.DsymDirForImages(app, uuids); found != "" {
			dir, err = found, nil
		}
	}
	if err != nil && build != "" {
		dir, err = syms.DsymDir(ctx, app, build)
	}
	switch {
	case errors.Is(err, ErrMappingPending):
		return stack, quiet(R8Pending)
	case err != nil:
		return stack, quiet(R8Missing)
	}
	dsymLock.Lock()
	out, named := symbolicate(stack, dir)
	dsymLock.Unlock()
	if !named {
		return stack, quiet(R8Missing)
	}
	return out, R8Done
}

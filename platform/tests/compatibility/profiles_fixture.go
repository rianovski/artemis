package main

import (
	"os"
	"path/filepath"
	"runtime"
	"runtime/pprof"
	"time"
)

var checksum uint64

//go:noinline
func cpuBaseline(x uint64) uint64 {
	for range 200000 {
		x = x*6364136223846793005 + 1
		x ^= x >> 31
	}
	return x
}

//go:noinline
func cpuComparison(x uint64) uint64 {
	for range 200000 {
		x ^= x << 13
		x ^= x >> 7
		x ^= x << 17
	}
	return x
}

//go:noinline
func heapFixture() [][]byte {
	var allocations [][]byte
	for i := range 32 {
		data := make([]byte, 128*1024)
		data[i] = byte(i)
		allocations = append(allocations, data)
	}
	return allocations
}

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func writeCPU(path string, work func(uint64) uint64) {
	file, err := os.Create(path)
	check(err)
	check(pprof.StartCPUProfile(file))
	deadline := time.Now().Add(450 * time.Millisecond)
	for time.Now().Before(deadline) {
		checksum = work(checksum + 1)
	}
	pprof.StopCPUProfile()
	check(file.Close())
}

func writeSnapshot(path, name string) {
	file, err := os.Create(path)
	check(err)
	check(pprof.Lookup(name).WriteTo(file, 0))
	check(file.Close())
}

//go:noinline
func goroutineFixture(ready chan<- struct{}, release <-chan struct{}) {
	ready <- struct{}{}
	<-release
}

func main() {
	runtime.GOMAXPROCS(1)
	runtime.MemProfileRate = 1
	if len(os.Args) != 2 {
		panic("usage: profiles_fixture OUTPUT_DIRECTORY")
	}
	output := os.Args[1]
	check(os.MkdirAll(output, 0755))
	writeCPU(filepath.Join(output, "baseline.pb.gz"), cpuBaseline)
	writeCPU(filepath.Join(output, "comparison.pb.gz"), cpuComparison)
	allocations := heapFixture()
	runtime.GC()
	runtime.GC()
	writeSnapshot(filepath.Join(output, "heap.pb.gz"), "heap")
	runtime.KeepAlive(allocations)
	ready, release := make(chan struct{}), make(chan struct{})
	defer close(release)
	for range 8 {
		go goroutineFixture(ready, release)
		<-ready
	}
	writeSnapshot(filepath.Join(output, "goroutine.pb.gz"), "goroutine")
	for range 4 {
		go goroutineFixture(ready, release)
		<-ready
	}
	writeSnapshot(filepath.Join(output, "goroutine_growth.pb.gz"), "goroutine")
	writeSnapshot(filepath.Join(output, "threadcreate.pb.gz"), "threadcreate")
}

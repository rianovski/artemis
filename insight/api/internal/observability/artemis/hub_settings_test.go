package artemis

import (
	"errors"
	"testing"
)

func TestHubSettingsValidation(t *testing.T) {
	good := HubGuardSettings{Enabled: true, HighPercent: 85, LowPercent: 75, MinAgeMinutes: 360}
	if err := ValidateHubSettings(HubSettings{Guards: map[string]HubGuardSettings{"tempo": good, "pyroscope": good}}); err != nil {
		t.Fatalf("defaults refused: %v", err)
	}
	for name, g := range map[string]HubGuardSettings{
		"high too low":     {HighPercent: 40, LowPercent: 30, MinAgeMinutes: 360},
		"high too high":    {HighPercent: 99, LowPercent: 80, MinAgeMinutes: 360},
		"low near high":    {HighPercent: 85, LowPercent: 81, MinAgeMinutes: 360},
		"low too low":      {HighPercent: 85, LowPercent: 5, MinAgeMinutes: 360},
		"recent data":      {HighPercent: 85, LowPercent: 75, MinAgeMinutes: 30},
		"older than store": {HighPercent: 85, LowPercent: 75, MinAgeMinutes: 8 * 24 * 60},
	} {
		if err := ValidateHubSettings(HubSettings{Guards: map[string]HubGuardSettings{"tempo": g}}); !errors.Is(err, ErrInvalidHubSettings) {
			t.Errorf("%s accepted: %v", name, err)
		}
	}
	if err := ValidateHubSettings(HubSettings{Guards: map[string]HubGuardSettings{"nope": good}}); !errors.Is(err, ErrInvalidHubSettings) {
		t.Errorf("unknown store accepted: %v", err)
	}
}

func TestHubSettingsDefaultEveryStore(t *testing.T) {
	custom := HubGuardSettings{HighPercent: 90, LowPercent: 80, MinAgeMinutes: 120}
	s := HubSettings{Guards: map[string]HubGuardSettings{"tempo": custom}}.withDefaults()
	if s.Guards["tempo"] != custom || s.Guards["pyroscope"] != DefaultHubGuard || len(s.Guards) != len(HubGuardStores) {
		t.Fatalf("defaults = %+v", s.Guards)
	}
}

func TestHubRetentionValidation(t *testing.T) {
	ok := HubSettings{RetentionHours: map[string]int{"traces": 7 * 24, "profiles": 24, "logs": 30 * 24}}
	if err := ValidateHubSettings(ok); err != nil {
		t.Fatalf("valid retention refused: %v", err)
	}
	for name, s := range map[string]HubSettings{
		"under a day":          {RetentionHours: map[string]int{"logs": 12}},
		"over the store's own": {RetentionHours: map[string]int{"traces": 31 * 24}},
		"metrics":              {RetentionHours: map[string]int{"metrics": 24}},
		// The guard keeps 2 days anyway, so 1 day of traces cannot be honoured.
		"below the guard's age": {Guards: map[string]HubGuardSettings{"tempo": {HighPercent: 85, LowPercent: 75, MinAgeMinutes: 2 * 24 * 60}}, RetentionHours: map[string]int{"traces": 24}},
	} {
		if err := ValidateHubSettings(s); !errors.Is(err, ErrInvalidHubSettings) {
			t.Errorf("%s accepted: %v", name, err)
		}
	}
	if got := (HubSettings{}).withDefaults().RetentionHours; got["traces"] != 360 || got["profiles"] != 360 || got["logs"] != 360 {
		t.Errorf("default retention = %v", got)
	}
}

func TestHubVolumeValidation(t *testing.T) {
	reported := []HubClaim{
		{Name: "unified-tempo-data", RequestedGiB: 100, MaxGrowthGiB: 50, Expandable: true},
		{Name: "data-artemis-loki-write-0", RequestedGiB: 10, MaxGrowthGiB: -1, Expandable: true},
		{Name: "fixed", RequestedGiB: 10, MaxGrowthGiB: 100, Expandable: false},
	}
	if err := validateHubVolumes(map[string]int{"unified-tempo-data": 150, "data-artemis-loki-write-0": 500, "fixed": 10}, reported); err != nil {
		t.Fatalf("valid sizes refused: %v", err)
	}
	for name, sizes := range map[string]map[string]int{
		"shrink":         {"unified-tempo-data": 50},
		"too much":       {"unified-tempo-data": 151},
		"over the cap":   {"data-artemis-loki-write-0": 4096},
		"unknown volume": {"other": 10},
		"not expandable": {"fixed": 20},
	} {
		if err := validateHubVolumes(sizes, reported); !errors.Is(err, ErrInvalidHubSettings) {
			t.Errorf("%s accepted: %v", name, err)
		}
	}
	// A size the volume already has, or has grown past, asks for nothing.
	got := grownVolumes(map[string]int{"unified-tempo-data": 100, "data-artemis-loki-write-0": 20, "gone": 30}, reported)
	if len(got) != 1 || got["data-artemis-loki-write-0"] != 20 {
		t.Errorf("grown = %v", got)
	}
}

func TestHubVolumeAlertValidation(t *testing.T) {
	ok := HubSettings{VolumeAlerts: map[string]HubVolumeAlert{"data-artemis-vmstorage-0": {WarningPercent: 70, CriticalPercent: 85}}, MetricRetentionDays: 60}
	if err := ValidateHubSettings(ok); err != nil {
		t.Fatalf("valid alerts refused: %v", err)
	}
	for name, s := range map[string]HubSettings{
		"warning too low":         {VolumeAlerts: map[string]HubVolumeAlert{"v": {WarningPercent: 40, CriticalPercent: 90}}},
		"critical below warning":  {VolumeAlerts: map[string]HubVolumeAlert{"v": {WarningPercent: 80, CriticalPercent: 80}}},
		"critical at 100":         {VolumeAlerts: map[string]HubVolumeAlert{"v": {WarningPercent: 80, CriticalPercent: 100}}},
		"name breaks the matcher": {VolumeAlerts: map[string]HubVolumeAlert{`v"}or vector(1)`: {WarningPercent: 80, CriticalPercent: 90}}},
		"retention too short":     {MetricRetentionDays: 3},
		"retention too long":      {MetricRetentionDays: 500},
	} {
		if err := ValidateHubSettings(s); !errors.Is(err, ErrInvalidHubSettings) {
			t.Errorf("%s accepted: %v", name, err)
		}
	}
	reported := []HubClaim{{Name: "data-artemis-vmstorage-0"}}
	if err := validateHubAlerts(map[string]HubVolumeAlert{"other": {80, 90}}, reported); !errors.Is(err, ErrInvalidHubSettings) {
		t.Errorf("unknown volume accepted: %v", err)
	}
	// A volume set back to the default is not stored.
	got := HubSettings{VolumeAlerts: map[string]HubVolumeAlert{"a": DefaultHubVolumeAlert, "b": {70, 85}}}.withDefaults()
	if len(got.VolumeAlerts) != 1 || got.VolumeAlerts["b"].WarningPercent != 70 {
		t.Errorf("alerts = %v", got.VolumeAlerts)
	}
}

func TestHubAutoGrowth(t *testing.T) {
	const gib = 1 << 30
	grow := map[string]HubAutoGrow{}
	for _, n := range []string{"a", "b", "c", "d", "e", "f", "h", "i"} {
		grow[n] = HubAutoGrow{AtPercent: 80, StepGiB: 10, MaxGiB: 100}
	}
	grow["b"] = HubAutoGrow{AtPercent: 80, StepGiB: 50, MaxGiB: 100}
	grow["e"] = HubAutoGrow{AtPercent: 80, StepGiB: 10, MaxGiB: 50}
	grow["f"] = HubAutoGrow{AtPercent: 80, StepGiB: 30, MaxGiB: 500}
	claim := func(name string, capacity, requested, room int) HubClaim {
		return HubClaim{Name: name, CapacityGiB: capacity, RequestedGiB: requested, MaxGrowthGiB: room, Expandable: true}
	}
	reported := []HubClaim{
		claim("a", 50, 50, 100), // past the mark: one step
		claim("b", 80, 80, 100), // capped at max
		claim("c", 50, 60, 100), // still growing
		claim("d", 50, 50, 100), // below the mark
		claim("e", 50, 50, 100), // at its cap
		claim("f", 50, 50, 12),  // little room left
		claim("g", 50, 50, 100), // not set to grow
		claim("h", 60, 60, 100), // grown, but the kubelet still shows 50 GiB
		claim("i", 50, 50, -1),  // room unknown
	}
	use := func(percent float64, capacityGiB float64) HubVolumeUse {
		return HubVolumeUse{UsedBytes: percent / 100 * capacityGiB * gib, CapacityBytes: capacityGiB * gib}
	}
	usage := map[string]HubVolumeUse{"a": use(85, 49), "b": use(90, 78), "c": use(95, 49), "d": use(70, 49), "e": use(99, 49),
		"f": use(81, 49), "g": use(99, 49), "h": use(97, 49), "i": use(99, 49)}
	got := hubAutoGrowth(grow, reported, usage)
	want := []HubGrowth{{"a", 50, 60}, {"b", 80, 100}, {"f", 50, 62}}
	if len(got) != len(want) {
		t.Fatalf("growth = %+v", got)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Errorf("growth[%d] = %+v, want %+v", i, got[i], want[i])
		}
	}
	if err := ValidateHubSettings(HubSettings{AutoGrow: map[string]HubAutoGrow{"a": {AtPercent: 40, StepGiB: 10, MaxGiB: 100}}}); !errors.Is(err, ErrInvalidHubSettings) {
		t.Errorf("mark below 50%% accepted: %v", err)
	}
	if err := validateHubGrowth(map[string]HubAutoGrow{"a": {AtPercent: 80, StepGiB: 10, MaxGiB: 40}}, reported); !errors.Is(err, ErrInvalidHubSettings) {
		t.Errorf("cap below the size accepted: %v", err)
	}
}

func TestHubTraceThinValidation(t *testing.T) {
	month := map[string]int{"traces": 30 * 24}
	thin := func(change func(*HubTraceThin)) *HubTraceThin {
		t := HubTraceThin{Enabled: true, FullDays: 15, SlowMs: 1000, SamplePercent: 1}
		change(&t)
		return &t
	}
	same := func(*HubTraceThin) {}
	for name, s := range map[string]HubSettings{
		"inside the retention":         {RetentionHours: month, TraceThin: thin(same)},
		"off, whatever the retention":  {TraceThin: thin(func(t *HubTraceThin) { t.Enabled = false })},
		"nothing sampled of the usual": {RetentionHours: month, TraceThin: thin(func(t *HubTraceThin) { t.SamplePercent = 0 })},
	} {
		if err := ValidateHubSettings(s); err != nil {
			t.Errorf("%s: %v", name, err)
		}
	}
	for name, s := range map[string]HubSettings{
		"as long as the default retention": {TraceThin: thin(same)},
		"no full day":                      {RetentionHours: month, TraceThin: thin(func(t *HubTraceThin) { t.FullDays = 0 })},
		"no slow time":                     {RetentionHours: month, TraceThin: thin(func(t *HubTraceThin) { t.SlowMs = 0 })},
		"over everything":                  {RetentionHours: month, TraceThin: thin(func(t *HubTraceThin) { t.SamplePercent = 101 })},
	} {
		if err := ValidateHubSettings(s); !errors.Is(err, ErrInvalidHubSettings) {
			t.Errorf("%s: got %v", name, err)
		}
	}
	if got := (HubSettings{RetentionHours: month, TraceThin: thin(same)}).withDefaults().TraceThin; got == nil || got.FullDays != 15 {
		t.Errorf("defaults dropped the rules: %+v", got)
	}
}

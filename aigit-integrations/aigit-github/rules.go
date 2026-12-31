package main

import (
	"reflect"
	"strconv"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type requiredCheck struct {
	Context     string  `json:"context"`
	Integration *uint64 `json:"integration_id,omitempty"`
}

type parameters struct {
	SkipCreate bool            `json:"do_not_enforce_on_create" kit:"optional"`
	Checks     []requiredCheck `json:"required_status_checks"`
	Strict     bool            `json:"strict_required_status_checks_policy"`
}

type rule struct {
	Parameters *parameters `json:"parameters,omitempty"`
	Type       string      `json:"type"`
}

type ruleset struct {
	Bypass      []any  `json:"bypass_actors" kit:"optional"`
	Conditions  object `json:"conditions"`
	Enforcement string `json:"enforcement"`
	Name        string `json:"name"`
	Rules       []rule `json:"rules"`
	Target      string `json:"target"`
}

func rules(cfg binding) ruleset {
	wanted := ruleset{
		Name: "aigit " + cfg.Branch, Target: "branch", Enforcement: "active", Bypass: []any{},
		Conditions: object{"ref_name": object{"include": []any{"refs/heads/" + cfg.Branch}, "exclude": []any{}}},
		Rules:      []rule{{Type: "deletion"}, {Type: "non_fast_forward"}},
	}
	if len(cfg.Checks) > 0 {
		params := &parameters{Strict: true}
		for _, name := range cfg.Checks {
			params.Checks = append(params.Checks, requiredCheck{Context: name, Integration: cfg.AppID})
		}
		wanted.Rules = append(wanted.Rules, rule{Type: "required_status_checks", Parameters: params})
	}
	return wanted
}

func ensureRules(cfg binding, dryRun bool) (bool, error) {
	path := "repos/" + cfg.Repo + "/rulesets"
	wanted := rules(cfg)
	var listing [][]struct {
		ID   *uint64 `json:"id"`
		Name *string `json:"name"`
	}
	if err := pages(path+"?includes_parents=false&per_page=100", &listing); err != nil {
		return false, err
	}
	for _, page := range listing {
		for _, item := range page {
			if item.Name == nil || *item.Name != wanted.Name {
				continue
			}
			if item.ID == nil {
				return false, kit.Errorf("github", "缺少规则集编号")
			}
			var current ruleset
			if err := get(path+"/"+strconv.FormatUint(*item.ID, 10), &current); err != nil {
				return false, err
			}
			if !current.covers(wanted) {
				return false, kit.Errorf("ruleset", "规则集 %d 与所需主干规则不一致，已保留，请仓库管理员核对", *item.ID)
			}
			return false, nil
		}
	}
	if !dryRun {
		if err := post(path, wanted); err != nil {
			return false, err
		}
	}
	return true, nil
}

func (actual ruleset) covers(wanted ruleset) bool {
	if actual.Target != "branch" || actual.Enforcement != "active" || !reflect.DeepEqual(actual.Conditions, wanted.Conditions) || len(actual.Bypass) > 0 {
		return false
	}
	for _, want := range wanted.Rules {
		found := false
		for _, have := range actual.Rules {
			if have.Type == want.Type && (want.Parameters == nil || have.Parameters.covers(want.Parameters)) {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

func (actual *parameters) covers(wanted *parameters) bool {
	if actual == nil || actual.SkipCreate || !actual.Strict {
		return false
	}
	for _, want := range wanted.Checks {
		found := false
		for _, have := range actual.Checks {
			if have.Context == want.Context && (want.Integration == nil || have.Integration != nil && *have.Integration == *want.Integration) {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

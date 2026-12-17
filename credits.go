package main

import (
	"encoding/json"
	"net/http"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/google/uuid"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
)

const codexCreditsURL = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits"

var grantID = regexp.MustCompile(`^[a-z0-9_-]{1,40}$`)

type resetCredit struct {
	ID           string `json:"id"`
	Label        string `json:"label"`
	Count        int    `json:"count"`
	Expires      string `json:"expires"`
	Confirmation string `json:"confirmation"`
}

func decodeCredits(provider string, raw []byte, now time.Time) ([]resetCredit, bool) {
	result := make([]resetCredit, 0)
	switch provider {
	case "codex":
		var data struct {
			Credits *[]struct {
				ID      string `json:"id"`
				Status  string `json:"status"`
				Type    string `json:"reset_type"`
				Expires string `json:"expires_at"`
			} `json:"credits"`
		}
		if json.Unmarshal(raw, &data) != nil || data.Credits == nil {
			return nil, false
		}
		for _, v := range *data.Credits {
			at, err := time.Parse(time.RFC3339, v.Expires)
			if err == nil && at.After(now) && v.ID != "" && len(v.ID) <= 256 && v.Status == "available" && v.Type == "codex_rate_limits" {
				result = append(result, resetCredit{ID: v.ID, Label: "Codex rate limits reset", Count: 1, Expires: v.Expires})
			}
		}
	case "claude":
		var data struct {
			Block *struct {
				Eligible *bool `json:"eligible"`
				Grants   []struct {
					ID     string   `json:"id"`
					Count  *int     `json:"resets_left"`
					Ends   *string  `json:"ends_at"`
					Paused bool     `json:"paused"`
					Usable bool     `json:"usable_now"`
					Type   string   `json:"type"`
					Gives  bool     `json:"gives_back_weekly"`
					Clears []string `json:"clears"`
				} `json:"grants"`
			} `json:"cedar_ember"`
		}
		if json.Unmarshal(raw, &data) != nil || data.Block == nil || data.Block.Eligible == nil {
			return nil, false
		}
		if !*data.Block.Eligible {
			return result, true
		}
		if data.Block.Grants == nil {
			return nil, false
		}
		for _, v := range data.Block.Grants {
			if !grantID.MatchString(v.ID) || v.Count == nil || *v.Count <= 0 || v.Paused || !v.Usable {
				continue
			}
			expiry := ""
			if v.Ends != nil {
				expiry = *v.Ends
				at, err := time.Parse(time.RFC3339, expiry)
				if err != nil || !at.After(now) {
					continue
				}
			}
			label := "Provider reset (scope unknown)"
			switch v.Type {
			case "session":
				label = "5-hour reset"
			case "weekly":
				label = "Weekly reset"
			case "full":
				label = "5-hour and weekly reset"
			}
			if v.Gives {
				label = "Fable reset; returns Fable weekly usage"
			}
			result = append(result, resetCredit{ID: v.ID, Label: label, Count: *v.Count, Expires: expiry})
		}
	default:
		return nil, false
	}
	sort.Slice(result, func(i, j int) bool { return result[i].Expires < result[j].Expires })
	return result, true
}

func (f *featureAPI) readCredits(c *gin.Context, a *auth.Auth) ([]resetCredit, bool) {
	headers, err := oauthHeaders(a)
	if err != nil {
		return nil, false
	}
	target := usageURL(a)
	if a.Provider == "codex" {
		target = codexCreditsURL
	}
	status, raw, err := f.request(c.Request.Context(), f.http, "GET", target, headers, nil)
	if err != nil || status != 200 {
		return nil, false
	}
	return accountCredits(a, raw)
}

func accountCredits(a *auth.Auth, raw []byte) ([]resetCredit, bool) {
	list, known := decodeCredits(a.Provider, raw, time.Now())
	for i := range list {
		list[i].Confirmation = identity(binding(a), list[i].ID, strconv.Itoa(list[i].Count), list[i].Expires)
	}
	return list, known
}

func (f *featureAPI) credits(c *gin.Context) {
	a, _, ok := f.selected(c, false)
	if !ok {
		return
	}
	list, known := f.readCredits(c, a)
	c.JSON(200, creditResponse(a, list, known))
}

func creditResponse(a *auth.Auth, list []resetCredit, known bool) gin.H {
	redeemable := a.Provider == "codex" && meta(a, "account_id") != "" || a.Provider == "claude" && meta(a, "organization_uuid") != ""
	return gin.H{"known": known, "credits": list, "identity": binding(a), "redeemable": redeemable}
}

func (f *featureAPI) redeem(c *gin.Context) {
	a, in, ok := f.selected(c, false)
	if !ok {
		return
	}
	if in.Identity == "" || in.Confirm == "" || in.Credit == "" {
		c.AbortWithStatus(400)
		return
	}
	list, known := f.readCredits(c, a)
	if !known {
		c.AbortWithStatus(409)
		return
	}
	var selected *resetCredit
	for i := range list {
		if list[i].ID == in.Credit && list[i].Confirmation == in.Confirm {
			selected = &list[i]
			break
		}
	}
	if selected == nil {
		c.AbortWithStatus(409)
		return
	}
	current, exists := f.manager.GetByID(a.ID)
	if !exists || current.Disabled || binding(current) != in.Identity {
		c.AbortWithStatus(409)
		return
	}
	headers, err := oauthHeaders(current)
	if err != nil {
		c.AbortWithStatus(409)
		return
	}
	requestID := resetRequestID(a, *selected)
	target := codexCreditsURL + "/consume"
	var body any = gin.H{"credit_id": in.Credit, "redeem_request_id": requestID}
	if a.Provider == "claude" {
		organization := meta(current, "organization_uuid")
		if _, err := uuid.Parse(organization); err != nil {
			c.AbortWithStatus(409)
			return
		}
		target = "https://api.anthropic.com/api/organizations/" + url.PathEscape(organization) + "/reset_rate_limits"
		body = gin.H{"program": "cedar_ember", "grant_id": in.Credit, "request_id": requestID}
	}
	status, raw, err := f.request(c.Request.Context(), f.http, http.MethodPost, target, headers, body)
	if err != nil || status != 200 {
		c.JSON(502, gin.H{"error": "Reset not confirmed. Refresh before retrying."})
		return
	}
	var result struct {
		Code   string `json:"code"`
		Result string `json:"result"`
	}
	_ = json.Unmarshal(raw, &result)
	outcome := result.Code
	if a.Provider == "claude" {
		outcome = result.Result
	}
	switch outcome {
	case "reset", "already_redeemed", "already_used", "nothing_to_reset", "not_limited", "no_credit", "ineligible":
	default:
		c.JSON(502, gin.H{"error": "Reset not confirmed. Refresh before retrying."})
		return
	}
	warning := ""
	if outcome == "reset" || outcome == "already_redeemed" || outcome == "already_used" {
		current, exists := f.manager.GetByID(a.ID)
		if !exists || current.Disabled || binding(current) != in.Identity {
			warning = "Provider confirmed reset; account changed, so proxy cooldown was not changed."
		} else if _, _, err := f.manager.ResetQuota(c.Request.Context(), a.ID); err != nil {
			warning = "Provider confirmed reset; proxy cooldown remains."
		}
	}
	c.JSON(200, gin.H{"outcome": outcome, "warning": warning})
}

func resetRequestID(a *auth.Auth, credit resetCredit) string {
	durable := identity(a.Provider, a.ID, meta(a, "account_id"), meta(a, "organization_uuid"), meta(a, "account_uuid"), credit.ID, strconv.Itoa(credit.Count), credit.Expires)
	return uuid.NewSHA1(uuid.NameSpaceURL, []byte("relay-reset:"+durable)).String()
}

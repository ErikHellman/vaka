package vaka

import "context"

// ProfileUpdate changes properties on a user or group profile. Set overwrites (a nil value
// removes the property), SetOnce only fills properties that have no value yet, Unset removes,
// Increment adds to numbers (negative subtracts).
type ProfileUpdate struct {
	Set       map[string]any
	SetOnce   map[string]any
	Unset     []string
	Increment map[string]float64
}

func (u ProfileUpdate) fill(item map[string]any) map[string]any {
	if len(u.Set) > 0 {
		item["set"] = u.Set
	}
	if len(u.SetOnce) > 0 {
		item["set_once"] = u.SetOnce
	}
	if len(u.Unset) > 0 {
		item["unset"] = u.Unset
	}
	if len(u.Increment) > 0 {
		item["increment"] = u.Increment
	}
	item["timestamp"] = nowMs()
	return item
}

// UpdateUser changes a user's profile properties.
func (c *Client) UpdateUser(userID string, u ProfileUpdate) {
	if !c.enabled() || userID == "" {
		return
	}
	c.enqueue(u.fill(map[string]any{"type": "user", "user_id": userID}))
}

// SetUserProperties sets properties on a user's profile, e.g. {"plan": "pro"}.
func (c *Client) SetUserProperties(userID string, props map[string]any) {
	c.UpdateUser(userID, ProfileUpdate{Set: props})
}

// UpdateGroup changes a group's (account's) profile properties.
func (c *Client) UpdateGroup(groupType, groupID string, u ProfileUpdate) {
	if !c.enabled() || groupType == "" || groupID == "" {
		return
	}
	c.enqueue(u.fill(map[string]any{"type": "group", "group_type": groupType, "group_id": groupID}))
}

// Group attributes events in ctx's scope to a group (account) and, when props is non-empty,
// sets the group's properties: Group(ctx, "company", "acme", map[string]any{"tier": "gold"}).
func (c *Client) Group(ctx context.Context, groupType, groupID string, props map[string]any) {
	if groupType == "" {
		return
	}
	ScopeFromContext(ctx).SetGroup(groupType, groupID)
	if len(props) > 0 {
		c.UpdateGroup(groupType, groupID, ProfileUpdate{Set: props})
	}
}

// SetUserProperties sets user profile properties with the current client.
func SetUserProperties(userID string, props map[string]any) {
	CurrentClient().SetUserProperties(userID, props)
}

// UpdateUser changes user profile properties with the current client.
func UpdateUser(userID string, u ProfileUpdate) { CurrentClient().UpdateUser(userID, u) }

// Group attributes events to a group and sets its properties with the current client.
func Group(ctx context.Context, groupType, groupID string, props map[string]any) {
	CurrentClient().Group(ctx, groupType, groupID, props)
}

package main

import (
	"errors"
	"fmt"
	"strconv"
	"strings"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
)

// Each person of Grafana is a service account of this namespace, which need not exist. Grafana may
// only impersonate those, so it can't become anyone else in the cluster.
const peopleNamespace = "hitari-grafana-people"

const peoplePrefix = "system:serviceaccount:" + peopleNamespace + ":"

type person struct {
	// What Kubernetes calls them.
	username string
	// What their role in Grafana lets them do is up to the RBAC of this group.
	group string
}

func personOf(user *backend.User) (person, error) {
	if user == nil || user.Login == "" {
		return person{}, errors.New("sign in to Grafana, so that Hītari knows who asks")
	}
	switch user.Role {
	case "Viewer", "Editor", "Admin":
	default:
		return person{}, fmt.Errorf("the role %q of Grafana may not use Hītari", user.Role)
	}
	username := peoplePrefix + accountName(user.Login)
	// The limit of the name of a service account, and of requestedBy.
	if len(username) > 253 {
		return person{}, errors.New("your login is too long to be a name in Kubernetes")
	}
	return person{username, "hitari:grafana:" + strings.ToLower(user.Role)}, nil
}

func isPlain(login string, i int) bool {
	return i >= 0 && i < len(login) &&
		(login[i] >= 'a' && login[i] <= 'z' || login[i] >= '0' && login[i] <= '9')
}

// accountName writes a login with only what the name of a service account may have. Two logins
// never get the same name, or one person could end what another raised.
func accountName(login string) string {
	var name strings.Builder
	for i := range len(login) {
		switch {
		case isPlain(login, i), login[i] == '.' && isPlain(login, i-1) && isPlain(login, i+1):
			name.WriteByte(login[i])
		default:
			// A name can't start with a hyphen.
			if i == 0 {
				name.WriteString("x-")
			}
			fmt.Fprintf(&name, "-%02x", login[i])
		}
	}
	return name.String()
}

// shown is the login behind a username of Kubernetes, or that username if it isn't of Grafana.
func shown(username string) string {
	name, ok := strings.CutPrefix(username, peoplePrefix)
	if !ok {
		return username
	}
	if strings.HasPrefix(name, "x--") {
		name = name[2:]
	}
	var login strings.Builder
	for i := 0; i < len(name); i++ {
		if name[i] != '-' {
			login.WriteByte(name[i])
			continue
		}
		if i+3 > len(name) {
			return username
		}
		char, err := strconv.ParseUint(name[i+1:i+3], 16, 8)
		if err != nil {
			return username
		}
		login.WriteByte(byte(char))
		i += 2
	}
	return login.String()
}

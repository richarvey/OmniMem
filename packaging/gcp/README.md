# The Google Compute Engine image

This is the Amazon Machine Image built on Google instead: Debian 13, the server `.deb`, the embedding model already downloaded, and the first-boot setup in `packaging/cloud`, which gives each instance its own MCP token. `scripts/gce-package.sh` builds it with Packer and tests it, for amd64 and arm64.

> **Nothing here has run against Google yet.** There was no project to run it in when it was written. The Packer template validates against the real plugin, the scripts pass `bash -n` and shellcheck, and the short check runs against a stand-in `gcloud`, but no image has been built. Expect the first real run to find something. What I'd look at first is listed at the end.

## What you need to set up

A short list, once:

1. **A project with billing on**, and its id. The examples call it `$P`.
2. **The Compute Engine API** switched on. It is the only one the build uses.

   ```bash
   gcloud services enable compute.googleapis.com --project "$P"
   ```

3. **A service account for the build**, with two roles on the project:

   - `roles/compute.instanceAdmin.v1`, to start and delete the build and test instances and to make the image
   - `roles/compute.securityAdmin`, for the firewall rule that lets the build machine in to them, which is made at the start of a run and deleted at the end

   ```bash
   gcloud iam service-accounts create omnimem-images --project "$P" \
     --display-name "OmniMem image builds"
   for role in roles/compute.instanceAdmin.v1 roles/compute.securityAdmin; do
     gcloud projects add-iam-policy-binding "$P" --condition=None \
       --member "serviceAccount:omnimem-images@$P.iam.gserviceaccount.com" --role "$role"
   done
   ```

   It doesn't need `roles/iam.serviceAccountUser`: the instances it starts are given no service account of their own. `securityAdmin` is wider than one firewall rule needs. A custom role with `compute.firewalls.create`, `compute.firewalls.delete`, `compute.firewalls.get` and `compute.networks.updatePolicy` would do instead.

4. **A key for it**, as a Forgejo secret:

   ```bash
   gcloud iam service-accounts keys create key.json \
     --iam-account "omnimem-images@$P.iam.gserviceaccount.com"
   fj actions secrets create GCP_SERVICE_ACCOUNT_KEY "$(cat key.json)"
   rm key.json
   ```

5. **The project id as a Forgejo variable**, `GCP_PROJECT`, in the repository's Actions settings.

That's all the build job needs. Until both the secret and the variable exist it says so and builds nothing.

Optional variables:

| Variable | What it is for | Default |
|----------|----------------|---------|
| `GCE_ZONE` | Where the build and test instances run | `europe-west4-a` |
| `OMNIMEM_GCE_NETWORK`, `OMNIMEM_GCE_SUBNET` | A network and subnetwork, for a project with no default network | the default network |

Things that will stop it, if the project sits in an organisation with these policies on:

- **`iam.disableServiceAccountKeyCreation`** refuses step 4. New organisations have it on by default. Either lift it for this project, or we move the job to workload identity federation, which needs the Forgejo runner to hand out OIDC tokens and isn't set up.
- **`compute.requireOsLogin`** makes instances ignore SSH keys in metadata, which is how Packer and the test sign in.
- **`compute.vmExternalIpAccess`** refuses the public addresses the build and the full test sign in at.

And check the project's quota for T2A CPUs in the zone. The arm64 build and its test use three single-CPU instances, never more than two at once.

## Running it

From CI, start the Build workflow by hand with **gce** ticked, or push a `v7.*` tag, which builds the AMIs too.

By hand, after `scripts/linux-package.sh` has left a `.deb` in `dist/linux`:

```bash
export GCP_PROJECT=my-project GOOGLE_APPLICATION_CREDENTIALS=$PWD/key.json
scripts/gce-package.sh arm64          # build it and test it
scripts/gce-package.sh --test IMAGE   # test an image already built
scripts/gce-package.sh --boots IMAGE  # the short check
```

It needs Docker, `ssh` and `ssh-keygen`. Packer runs in a container, and so does `gcloud` when the machine has none. Without a key file it uses a `gcloud` that is already signed in, plus `gcloud auth application-default login` for Packer.

## What gets made

- **An image** named `omnimem-<version>-<arch>-<date>-<time>`, with dots in the version turned into hyphens since Google's names don't take them: `omnimem-7-3-0-arm64-20261210-0930`. It carries the labels `omnimem-version` and `arch`.
- **In a family.** A release joins `omnimem-amd64` or `omnimem-arm64`, so `--image-family=omnimem-arm64` always means the newest release. A version with a `-` in it (`7.3.0-rc1`, `7.3.0-dev`) joins `omnimem-dev-<arch>` instead, the same rule that keeps Docker's `latest` on releases.
- **For every region at once.** A Google image is one global resource, so there is no copying step and no list of ids for each region, which is most of what `ami-package.sh --copy` does.
- **Private to the project.** Letting other people launch it is a separate step, as publishing the AMI is: `gcloud compute images add-iam-policy-binding IMAGE --member=allAuthenticatedUsers --role=roles/compute.imageUser`.

Every image is kept until someone deletes it. They cost a few pence a month each. To see them and clear out old ones:

```bash
gcloud compute images list --project "$P" --filter="family~^omnimem" \
  --format="table(name,family,creationTimestamp)"
gcloud compute images delete IMAGE --project "$P"
```

Everything else a run makes is removed when it ends, however it ends: the build instance (Packer's), the test instances, the firewall rule and the SSH key. Test instances carry the label `purpose=omnimem-image-test` and the build instance `purpose=omnimem-image-build`, so a run that was killed outright can be tidied by label.

The machine types are `e2-small` for amd64 and `t2a-standard-1` for arm64. T2A only exists in `us-central1`, `europe-west4` and `asia-southeast1`, which is why the default zone is `europe-west4-a`. That only limits where the image is built. Once built it starts on any arm64 machine type in any zone that has one.

## How Google's Debian differs from AWS's

The image has the same contents as the AMI. What differs is who sets an instance up:

- **No cloud-init.** Google's Debian images have its guest agent instead. There is no user data: a launch passes a `startup-script` in metadata, which the agent runs as root on every boot, after the network is up. The short check uses one.
- **Sign-in users come from metadata.** The agent makes a user for each key in the instance's or the project's `ssh-keys` metadata and lets it use `sudo`. There is no `admin` user as on AWS, which is why `omnimem-info` says `YOU@INSTANCE` on Google. With OS Login on, the users are IAM's instead and metadata keys are ignored. The image works with either. The build and the test switch OS Login off for their own instances, with `enable-oslogin=FALSE`.
- **The build's own user is deleted.** Packer signs in as `packer`, a user the agent makes for it. `provision.sh` stops the agent, deletes that user and the agent's list of users as its last act, and the test fails if the account is still there.
- **SSH host keys** are removed from the image and made again by the agent on each new instance.
- **The metadata server** is at the same address as AWS's but speaks differently. `instance-setup` asks it for the instance's names and addresses with the `Metadata-Flavor: Google` header, and `enrol` reads the `omnimem-enrol-code` attribute from it (see [docs/cloud.md](../../docs/cloud.md#launching-an-instance-with-a-code)).
- **No service account is needed.** OmniMem calls none of Google's APIs. One thing would want one later: proving to OmniMem Cloud that an instance came from this image, which uses the metadata server's signed identity token, and that token only exists on an instance that has a service account.

## What to check on the first real run

In the order I'd expect trouble:

1. **Deleting the `packer` user while Packer is still signed in as it.** `userdel --force` allows it and the script ends straight after, but Packer has to collect the exit status over that same connection. If the build hangs or fails right at the end, this is why. The fallback is to leave the account without a key, which the agent does on the next boot anyway.
2. **Roles.** I believe `compute.instanceAdmin.v1` covers making the image. If image creation is refused, add `roles/compute.storageAdmin`.
3. **The guest agent's unit names** in `provision.sh` (`google-guest-agent.service`, and `google-guest-agent-manager.service` on newer agents). Stopping one that doesn't exist is ignored.
4. **The serial console marker** in the short check. The startup script prints it and also writes it to `/dev/console`. If the agent logs startup scripts differently on Debian 13, the check times out with the image itself fine.
5. **Where the runner connects from.** The firewall rule lets in the address `checkip.amazonaws.com` reports. If the runner reaches Google some other way (through NAT64, say), set `OMNIMEM_GCE_SOURCES` to the right ranges.
6. **`CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE`**, which is how the script hands `gcloud` the key file without `gcloud auth activate-service-account` writing it into a config folder.
7. **Guest OS features.** The image should inherit `UEFI_COMPATIBLE`, `GVNIC` and the rest from Debian's. The build writes what it got into `dist/gcp/images-<arch>.txt`, so look there.

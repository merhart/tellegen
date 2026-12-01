# The OCHRE reference environment for the dwelling comparison.
# Pinned so the frozen references under crates/tellegen-dwelling/tests/data/ochre
# can be regenerated; requirements.lock records the resolved versions.
# The full image, not slim: importing ochre loads tkinter for its GUI module.
FROM python:3.12-bookworm
COPY requirements.lock /tmp/requirements.lock
RUN pip install --no-cache-dir --no-deps -r /tmp/requirements.lock
WORKDIR /work

# The OCHRE reference environment for the dwelling comparison.
# Pinned so the frozen references under crates/tellegen-dwelling/tests/data/ochre
# can be regenerated; requirements.lock records the resolved versions.
# The full image, not slim: importing ochre loads tkinter for its GUI module.
FROM python:3.12-bookworm
COPY requirements.lock /tmp/requirements.lock
RUN pip install --no-cache-dir --no-deps -r /tmp/requirements.lock
# OCHRE iterates over Python sets, among them the floating nodes of an RC
# network. A fixed hash seed fixes their order, so a rerun writes the same bytes.
ENV PYTHONHASHSEED=0
WORKDIR /work
